// SPDX-License-Identifier: GPL-3.0-or-later
//! The code index of the linked files. One bkpt-code process serves this
//! view, from the first layer that shows files until the view goes away. It
//! reads the files as they are saved, and writes and publishes nothing.

use super::super::SystemGraphView;
use super::{Block, Code, Declaration, Kind, Relation, Stage, roots};
use crate::{code_impact::supports_code, preferences};
use anyhow::{Context as _, Result, anyhow, bail, ensure};
use bkpt_protocol::code::{self, Command, Coverage, IndexConfig, Output, RelationKind, SymbolKind};
use bkpt_toolkit_client::code::{Broken, CodeClient};
use futures::{
    StreamExt as _,
    channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded},
    future::{Either, select},
};
use gpui::{AppContext as _, AsyncApp, Context, Task, WeakEntity};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    pin::pin,
    sync::Arc,
    time::{Duration, SystemTime},
};
use util::ResultExt as _;

/// Files are indexed again when none changed for this long.
const SETTLED: Duration = Duration::from_millis(750);
/// More changed files than this are cheaper to read as a new index.
const MOST_RELOADED: usize = 64;
const MOST_ROOTS: usize = 256;
/// What one graph may take of Studio's memory. bkpt-code itself holds more.
const MOST_DECLARATIONS: usize = 200_000;
const MOST_RELATIONS: usize = 600_000;
/// How much of its first lines tells how a declaration is written.
const SIGNATURE_LINES: usize = 6;
const SIGNATURE_LENGTH: usize = 160;

/// The folders to index, and the files that layers show.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Scope {
    root: PathBuf,
    folders: BTreeSet<String>,
    /// There were too many folders, so they are ones further up.
    widened: bool,
    files: BTreeSet<String>,
}

impl Scope {
    /// `files` are paths from `root` of files that are there.
    pub(super) fn new<'a>(root: &Path, files: impl Iterator<Item = &'a str>) -> Self {
        let files: BTreeSet<String> = files.filter(|path| supports_code(Path::new(path))).map(str::to_owned).collect();
        let (folders, widened) = roots(files.iter().map(String::as_str), MOST_ROOTS);
        Self { root: root.to_owned(), folders, widened, files }
    }

    /// The path of an indexed file from the root, with `/`.
    fn relative(&self, path: &Path) -> Option<String> {
        let relative = path.strip_prefix(&self.root).ok()?.to_str()?.replace('\\', "/");
        let mut around = relative.match_indices('/').filter_map(|(at, _)| relative.get(..at));
        let within = self.folders.contains(".") || around.any(|folder| self.folders.contains(folder));
        (within && supports_code(path)).then_some(relative)
    }
}

#[derive(Default)]
pub(in super::super) struct Index {
    code: Option<Arc<Code>>,
    stage: Stage,
    /// A layer that shows files was open or drawn.
    wanted: bool,
    scope: Arc<Scope>,
    /// What the last run was for.
    asked: Option<Arc<Scope>>,
    /// The indexed files that changed since then.
    changed: BTreeSet<String>,
    again: bool,
    settling: Option<Task<()>>,
    wake: Option<UnboundedSender<()>>,
    following: Option<Task<()>>,
}

impl Index {
    pub(super) fn known(&self) -> (Option<Arc<Code>>, Stage) {
        (self.code.clone(), self.stage.clone())
    }

    pub(in super::super) fn failed(&self) -> bool {
        matches!(self.stage, Stage::Failed(_))
    }

    /// Ends the process and forgets what was to do. What it found stays, and
    /// the next layer that shows files has all of it read again.
    fn stop(&mut self) {
        let stage = if self.code.is_some() { std::mem::take(&mut self.stage) } else { Stage::default() };
        *self = Self { code: self.code.take(), stage, scope: self.scope.clone(), ..Self::default() };
    }

    /// The next run, when there is something to do and the files settled.
    fn next_run(&mut self) -> Option<Run> {
        let moved = self.asked.as_ref() != Some(&self.scope);
        let due = moved || self.again || !self.changed.is_empty();
        if !self.wanted || !due || self.settling.is_some() || self.scope.folders.is_empty() {
            return None;
        }
        self.asked = Some(self.scope.clone());
        let changed = std::mem::take(&mut self.changed);
        let whole = std::mem::take(&mut self.again) || moved || changed.len() > MOST_RELOADED;
        if self.code.is_none() {
            self.stage = Stage::Indexing;
        }
        Some(Run { scope: self.scope.clone(), changed, whole })
    }
}

struct Run {
    scope: Arc<Scope>,
    changed: BTreeSet<String>,
    whole: bool,
}

/// What a file was when it was read.
type Stat = (Option<SystemTime>, u64);

/// The process and what it was asked so far. It moves to the background for
/// each run.
#[derive(Default)]
struct Worker {
    client: Option<CodeClient>,
    /// A later version of a file must have a higher number.
    version: u64,
    coverage: Coverage,
    /// The folders and the files bkpt-code did not take, and why.
    refused: BTreeMap<String, String>,
    /// What each file that layers show was just before bkpt-code read it.
    indexed: HashMap<String, Stat>,
    /// How the declarations of each file are written, by their ids, as long
    /// as the file is the one that was indexed.
    written: HashMap<String, (Stat, HashMap<String, Written>)>,
}

#[derive(Clone, Default)]
struct Written {
    signature: String,
    block: Option<Block>,
}

impl Worker {
    async fn run(&mut self, run: &Run) -> Result<Code> {
        let mut whole = run.whole;
        if self.client.as_ref().is_none_or(|client| !client.healthy()) {
            self.client = None;
            let executable = preferences::code_executable(&preferences::path(), &run.scope.root).map_err(anyhow::Error::msg)?;
            self.client = Some(CodeClient::preview(&executable).await?);
            whole = true;
        }
        if whole {
            self.indexed = run.scope.files.iter().filter_map(|path| Some((path.clone(), stat(&run.scope.root.join(path))?))).collect();
            self.index(&run.scope).await?;
        } else {
            for path in run.changed.intersection(&run.scope.files) {
                match stat(&run.scope.root.join(path)) {
                    Some(stat) => self.indexed.insert(path.clone(), stat),
                    None => self.indexed.remove(path),
                };
            }
            self.reload(&run.changed).await?;
        }
        let (nodes, edges) = self.graph().await?;
        Ok(self.code(&run.scope, nodes, edges))
    }

    fn client(&mut self) -> Result<&mut CodeClient> {
        self.client.as_mut().context(Broken::Stopped)
    }

    async fn index(&mut self, scope: &Scope) -> Result<()> {
        self.refused.clear();
        let mut folders = scope.folders.clone();
        loop {
            let config = IndexConfig { roots: folders.iter().cloned().collect(), use_saved_scope: false, ..IndexConfig::default() };
            let response = self.client()?.request(Command::Index { root: scope.root.clone(), config }).await?;
            let error = match (response.result, response.error) {
                (Some(Output::Status { coverage }), _) => {
                    self.coverage = coverage;
                    return Ok(());
                }
                (_, error) => error.unwrap_or_else(|| "Unexpected answer".to_owned()),
            };
            // An ignored folder or a link fails the whole index, and must not
            // cost the others theirs.
            let mut words = error.split_whitespace().map(|word| word.trim_end_matches([':', ',', '.']));
            let refused = words.find(|word| folders.contains(*word)).map(str::to_owned).filter(|_| folders.len() > 1);
            let Some(refused) = refused else { bail!(error) };
            folders.remove(&refused);
            self.refused.insert(refused, error);
        }
    }

    async fn reload(&mut self, changed: &BTreeSet<String>) -> Result<()> {
        for path in changed {
            self.version += 1;
            let command = Command::Reload { path: path.clone(), version: self.version };
            let response = self.client()?.request(command).await?;
            self.refused.remove(path);
            match (response.result, response.error) {
                (Some(Output::Status { coverage }), _) => self.coverage = coverage,
                // The index left it out for a reason that still holds.
                (_, Some(error)) if error.starts_with("Document is outside") || error.starts_with("Document is ignored") => {}
                (_, Some(error)) => {
                    self.refused.insert(path.clone(), error);
                }
                _ => {}
            }
        }
        Ok(())
    }

    async fn graph(&mut self) -> Result<(Vec<code::GraphNode>, Vec<code::GraphEdge>)> {
        let (mut nodes, mut edges) = (Vec::new(), Vec::new());
        let mut revision = None;
        loop {
            let command = Command::Graph { node_offset: nodes.len(), edge_offset: edges.len(), revision };
            let page = self.client()?.request(command).await?;
            revision = Some(page.revision);
            let Some(Output::Graph { nodes: more_nodes, edges: more_edges, node_total, edge_total }) = page.result else {
                bail!(page.error.unwrap_or_else(|| "Unexpected answer".to_owned()));
            };
            ensure!(
                node_total <= MOST_DECLARATIONS && edge_total <= MOST_RELATIONS,
                "{node_total} declarations and {edge_total} links between them are more than Studio shows ({MOST_DECLARATIONS} and {MOST_RELATIONS})"
            );
            let moved = !more_nodes.is_empty() || !more_edges.is_empty();
            nodes.extend(more_nodes);
            edges.extend(more_edges);
            if nodes.len() >= node_total && edges.len() >= edge_total {
                return Ok((nodes, edges));
            }
            ensure!(moved, "bkpt-code sent only a part of its graph");
        }
    }

    fn code(&mut self, scope: &Scope, nodes: Vec<code::GraphNode>, edges: Vec<code::GraphEdge>) -> Code {
        let mut places = vec![None; nodes.len()];
        let mut declarations: Vec<Declaration> = Vec::with_capacity(nodes.len());
        for (node, place) in nodes.into_iter().zip(&mut places).filter(|(node, _)| node.snapshots & code::CURRENT != 0) {
            *place = u32::try_from(declarations.len()).ok();
            let (symbol, boundary) = (node.symbol, node.current_boundary);
            declarations.push(Declaration {
                id: symbol.id,
                name: symbol.name,
                kind: kind(symbol.kind),
                path: symbol.path,
                first_line: symbol.start_line,
                last_line: symbol.end_line,
                signature: String::new(),
                block: None,
                unresolved: boundary.unresolved_calls,
                indirect: boundary.indirect_calls,
            });
        }
        let place = |at: u32| places.get(at as usize).copied().flatten();
        let relations = edges.into_iter().filter(|edge| edge.snapshots & code::CURRENT != 0).filter_map(|edge| {
            Some(Relation { from: place(edge.caller)?, to: place(edge.callee)?, call: edge.relation == RelationKind::Calls })
        });
        let relations = relations.collect();
        self.sign(scope, &mut declarations);
        let within = |path: &str, folder: &str| path.strip_prefix(folder).is_some_and(|rest| rest.starts_with('/'));
        let mut omitted: HashMap<String, String> =
            self.coverage.omitted_files.iter().map(|file| (file.path.clone(), file.reason.clone())).collect();
        for (refused, reason) in &self.refused {
            let files = scope.files.iter().filter(|path| *path == refused || within(path, refused));
            omitted.extend(files.map(|path| (path.clone(), reason.clone())));
        }
        let mut notes: Vec<String> = Vec::new();
        if scope.widened {
            notes.push(format!("The files lie in more than {MOST_ROOTS} folders, so the folders around them are indexed"));
        }
        notes.extend(self.refused.iter().filter(|(path, _)| scope.folders.contains(*path)).map(|(_, reason)| format!("Not indexed: {reason}")));
        Code::new(declarations, relations, omitted).with_notes(notes)
    }

    /// Reads how the declarations of the files that layers show are written,
    /// and which lines they have.
    fn sign(&mut self, scope: &Scope, declarations: &mut [Declaration]) {
        let mut of_file: HashMap<&str, Vec<&mut Declaration>> = HashMap::new();
        for declared in declarations {
            if let Some(path) = scope.files.get(&declared.path) {
                of_file.entry(path).or_default().push(declared);
            }
        }
        self.written.retain(|path, _| of_file.contains_key(path.as_str()));
        for (path, declared) in of_file {
            let file = scope.root.join(path);
            let Some(before) = stat(&file) else { continue };
            let kept = self.written.get(path).filter(|(of, _)| *of == before);
            if let Some((_, written)) = kept {
                for declared in declared {
                    let written = written.get(&declared.id).cloned().unwrap_or_default();
                    (declared.signature, declared.block) = (written.signature, written.block);
                }
                continue;
            }
            let Some(text) = std::fs::read(&file).log_err() else { continue };
            // Lines of another version of the file would stand for the wrong
            // declaration.
            let same = before.0.is_some() && self.indexed.get(path) == Some(&before) && stat(&file) == Some(before);
            let text = String::from_utf8_lossy(&text);
            let lines: Vec<&str> = text.lines().collect();
            let mut written = HashMap::new();
            for declared in declared {
                declared.signature = signature(&lines, declared);
                declared.block = Block::of(&lines, (declared.first_line, declared.last_line)).filter(|_| same);
                written.insert(declared.id.clone(), Written { signature: declared.signature.clone(), block: declared.block });
            }
            if same {
                self.written.insert(path.to_owned(), (before, written));
            }
        }
    }
}

fn stat(file: &Path) -> Option<Stat> {
    let metadata = std::fs::metadata(file).ok()?;
    Some((metadata.modified().ok(), metadata.len()))
}

/// The first lines of a declaration up to its body, as one. Empty when they
/// do not have its name: then the file is not what was indexed.
fn signature(lines: &[&str], declared: &Declaration) -> String {
    let first = (declared.first_line as usize).saturating_sub(1);
    let count = (declared.last_line.saturating_sub(declared.first_line) as usize + 1).min(SIGNATURE_LINES);
    let mut signature = String::new();
    for line in lines.iter().skip(first).take(count).map(|line| line.trim()) {
        if !signature.is_empty() {
            signature.push(' ');
        }
        signature.push_str(line);
        if line.contains(['{', ';']) || signature.len() > SIGNATURE_LENGTH {
            break;
        }
    }
    let name = declared.name.rsplit("::").next().unwrap_or(&declared.name);
    if !signature.contains(name) {
        return String::new();
    }
    let body = signature.find('{').filter(|at| *at > 0).unwrap_or(signature.len());
    let shown: String = signature.chars().take(signature.get(..body).map_or(0, |text| text.chars().count()).min(SIGNATURE_LENGTH)).collect();
    shown.trim_end().to_owned()
}

fn kind(kind: SymbolKind) -> Kind {
    match kind {
        SymbolKind::Function => Kind::Function,
        SymbolKind::Method => Kind::Method,
        SymbolKind::Struct => Kind::Struct,
        SymbolKind::Class => Kind::Class,
        SymbolKind::Union => Kind::Union,
        SymbolKind::Enum => Kind::Enum,
        SymbolKind::EnumVariant => Kind::Variant,
        SymbolKind::Typedef => Kind::Typedef,
        SymbolKind::TypeAlias => Kind::TypeAlias,
        SymbolKind::Trait => Kind::Trait,
        SymbolKind::Module => Kind::Module,
        SymbolKind::Namespace => Kind::Namespace,
        SymbolKind::Constant => Kind::Constant,
        SymbolKind::Static => Kind::Static,
        SymbolKind::Variable => Kind::Variable,
        SymbolKind::Field => Kind::Field,
        SymbolKind::Macro => Kind::Macro,
    }
}

/// Why there is no index, in the words a card shows.
fn reason(error: &anyhow::Error) -> String {
    match error.downcast_ref::<Broken>() {
        Some(Broken::Protocol { app, service }) => {
            format!("bkpt-code speaks protocol {service} and Studio needs {app}. Choose another bkpt-code with Indexer in Code Impact")
        }
        Some(Broken::Stopped) => "bkpt-code stopped".to_owned(),
        None => format!("{error:#}"),
    }
}

impl SystemGraphView {
    pub(super) fn set_code_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        let index = &mut self.inside.index;
        if *index.scope == scope {
            return;
        }
        if index.scope.root != scope.root || scope.folders.is_empty() {
            *index = Index { wanted: index.wanted, ..Index::default() };
        }
        index.scope = Arc::new(scope);
        self.follow_code(cx);
    }

    /// A layer that shows files is open or drawn: from here on the index
    /// follows them.
    pub(in super::super) fn want_code(&mut self, cx: &mut Context<Self>) {
        if !std::mem::replace(&mut self.inside.index.wanted, true) {
            self.follow_code(cx);
        }
    }

    /// No window shows the graph any more.
    pub(crate) fn stop_code(&mut self) {
        self.inside.index.stop();
    }

    pub(in super::super) fn code_failed(&self) -> bool {
        self.inside.index.failed()
    }

    pub(in super::super) fn retry_code(&mut self, cx: &mut Context<Self>) {
        self.inside.index.again = true;
        self.follow_code(cx);
    }

    /// Files changed on disk, also ones that no link names.
    pub(super) fn code_changed<'a>(&mut self, paths: impl Iterator<Item = &'a Path>, cx: &mut Context<Self>) {
        let index = &mut self.inside.index;
        if !index.wanted {
            return;
        }
        let changed: Vec<String> = paths.filter_map(|path| index.scope.relative(path)).collect();
        if changed.is_empty() {
            return;
        }
        // With more than this all of them are read again anyway.
        let room = (MOST_RELOADED + 1).saturating_sub(index.changed.len());
        index.changed.extend(changed.into_iter().take(room));
        index.settling = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLED).await;
            this.update(cx, |this, cx| {
                this.inside.index.settling = None;
                this.follow_code(cx);
            })
            .log_err();
        }));
    }

    /// Wakes the task that runs the index, or starts it.
    fn follow_code(&mut self, cx: &mut Context<Self>) {
        let index = &mut self.inside.index;
        if !index.wanted || index.scope.folders.is_empty() {
            return;
        }
        if let Some(wake) = &index.wake {
            wake.unbounded_send(()).log_err();
            return;
        }
        let (wake, woken) = unbounded();
        index.wake = Some(wake);
        index.following = Some(cx.spawn(async move |this, cx| follow(this, woken, cx).await));
    }

    fn set_code(&mut self, made: Result<Code>, cx: &mut Context<Self>) {
        let index = &mut self.inside.index;
        match made {
            Ok(code) => {
                index.code = Some(Arc::new(code));
                index.stage = Stage::Ready;
            }
            Err(error) => {
                log::warn!("The code index of the System Graph failed: {error:#}");
                index.stage = Stage::Failed(reason(&error));
            }
        }
        cx.notify();
    }
}

/// Runs the index whenever there is something to do, one run at a time. The
/// process ends with this task.
async fn follow(this: WeakEntity<SystemGraphView>, mut woken: UnboundedReceiver<()>, cx: &mut AsyncApp) {
    let mut worker = Worker::default();
    loop {
        let next = this.update(cx, |this, cx| {
            let run = this.inside.index.next_run();
            if run.is_some() {
                cx.notify();
            }
            run
        });
        let Ok(next) = next else { return };
        let Some(run) = next else {
            let client = worker.client.as_mut().filter(|client| client.healthy());
            let ended = match client {
                Some(client) => match select(pin!(client.ended()), woken.next()).await {
                    Either::Left(_) => true,
                    Either::Right((Some(()), _)) => false,
                    Either::Right((None, _)) => return,
                },
                None if woken.next().await.is_none() => return,
                None => false,
            };
            if ended {
                worker.client = None;
                if this.update(cx, |this, cx| this.set_code(Err(anyhow!(Broken::Stopped)), cx)).is_err() {
                    return;
                }
            }
            continue;
        };
        let work = cx.background_spawn(async move {
            let made = worker.run(&run).await;
            (worker, made)
        });
        let (returned, made) = work.await;
        worker = returned;
        if this.update(cx, |this, cx| this.set_code(made, cx)).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_change_to_a_file_in_an_indexed_folder_is_followed() {
        let root = Path::new("project");
        let scope = Scope::new(root, ["src/a.c", "lib/deep/b.rs", "docs/a.md"].into_iter());
        assert_eq!(scope.folders, ["lib/deep", "src"].map(str::to_owned).into());
        let relative = |path: &str| scope.relative(&root.join(path));
        assert_eq!(relative("src/more/c.h").as_deref(), Some("src/more/c.h"), "also one that nothing links");
        for other in ["src/notes.md", "lib/c.rs", "srcs/a.c", "a.c"] {
            assert_eq!(relative(other), None, "{other}");
        }
        assert_eq!(scope.relative(Path::new("elsewhere/src/a.c")), None);
    }

    #[test]
    fn a_run_takes_what_changed_and_the_next_one_what_changed_since() {
        let mut index = Index { scope: Arc::new(Scope::new(Path::new("p"), ["src/a.c"].into_iter())), ..Index::default() };
        assert!(index.next_run().is_none(), "nothing asked for it");
        index.wanted = true;
        assert!(index.next_run().is_some_and(|run| run.whole));
        assert_eq!(index.stage, Stage::Indexing);
        assert!(index.next_run().is_none());
        index.changed.insert("src/a.c".to_owned());
        assert!(index.next_run().is_some_and(|run| !run.whole && run.changed.len() == 1));
        index.changed.extend((0..=MOST_RELOADED).map(|at| format!("src/{at}.c")));
        assert!(index.next_run().is_some_and(|run| run.whole));
        index.again = true;
        assert!(index.next_run().is_some_and(|run| run.whole));
        assert!(index.next_run().is_none());
        index.code = Some(Arc::new(Code::default()));
        index.changed.insert("src/a.c".to_owned());
        index.stop();
        assert!(index.next_run().is_none(), "no window shows the graph");
        assert!(index.code.is_some());
        index.wanted = true;
        assert!(index.next_run().is_some_and(|run| run.whole), "nothing followed the files meanwhile");
    }

    #[test]
    fn a_signature_is_what_stands_before_the_body_and_has_the_name() {
        let text = ["/* old */", "static int", "aim(struct port *port,", "    int speed)", "{", "    return 0;", "}", "#define MOST 3"];
        let signed = |name: &str, first_line: u32, last_line: u32| {
            let declared = Declaration {
                id: String::new(),
                name: name.to_owned(),
                kind: Kind::Function,
                path: String::new(),
                first_line,
                last_line,
                signature: String::new(),
                block: None,
                unresolved: 0,
                indirect: 0,
            };
            signature(&text, &declared)
        };
        assert_eq!(signed("aim", 2, 7), "static int aim(struct port *port, int speed)");
        assert_eq!(signed("MOST", 8, 8), "#define MOST 3");
        assert_eq!(signed("gone", 2, 7), "", "the file is another one now");
        assert_eq!(signed("aim", 40, 41), "");
    }

    #[test]
    fn the_lines_of_a_declaration_are_kept_only_from_the_file_that_was_indexed() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let file = folder.path().join("a.c");
        std::fs::write(&file, "int a;\nint b(void)\n{\n}\n")?;
        let scope = Scope::new(folder.path(), ["a.c"].into_iter());
        let declared = || Declaration {
            id: "b".to_owned(),
            name: "b".to_owned(),
            kind: Kind::Function,
            path: "a.c".to_owned(),
            first_line: 2,
            last_line: 4,
            signature: String::new(),
            block: None,
            unresolved: 0,
            indirect: 0,
        };
        let mut worker = Worker::default();
        let mut signed = |indexed: Option<Stat>| {
            worker.indexed = indexed.map(|stat| ("a.c".to_owned(), stat)).into_iter().collect();
            let mut declarations = [declared()];
            worker.sign(&scope, &mut declarations);
            let [declared] = declarations;
            (declared.signature, declared.block)
        };
        let first = stat(&file);
        let block = Block::of(&["int a;", "int b(void)", "{", "}"], (2, 4));
        assert_eq!(signed(first), ("int b(void)".to_owned(), block));
        assert_eq!(signed(first), ("int b(void)".to_owned(), block), "as it was kept");
        std::fs::write(&file, "int a;\nint b(void) { return 1;\n}\nint c;\n")?;
        assert_eq!(signed(first), ("int b(void)".to_owned(), None), "it changed after it was indexed");
        assert_ne!(signed(stat(&file)).1, block);
        assert!(signed(stat(&file)).1.is_some(), "indexed again");
        Ok(())
    }

    #[test]
    fn each_trouble_has_its_own_words() {
        let old = anyhow!(Broken::Protocol { app: 5, service: 4 }).context("Cannot connect to bkpt-code");
        assert!(reason(&old).starts_with("bkpt-code speaks protocol 4 and Studio needs 5"));
        assert_eq!(reason(&anyhow!(Broken::Stopped)), "bkpt-code stopped");
        assert_eq!(reason(&anyhow!("Too many calls")), "Too many calls");
    }
}
