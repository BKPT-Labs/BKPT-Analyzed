// SPDX-License-Identifier: GPL-3.0-or-later
//! The code index of the linked files. One bkpt-code process serves this
//! view, from the first layer that shows files until the view goes away. It
//! reads the files as they are saved, and writes and publishes nothing.

use super::super::{SystemGraphView, context_panel::path_key, plain_path};
use super::{Block, Code, Declaration, Kind, Lines, Relation, Spelling, Stage, roots};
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

/// Files that change on disk are indexed again when none changed for this
/// long: a build or another branch writes many, and some more than once.
const SETTLED: Duration = Duration::from_millis(750);
/// An editor saved a file as a whole. This is for the others saved with it.
const SAVED: Duration = Duration::from_millis(50);
/// More changed files than this are read as a new index: a service that can not
/// take them together makes its graph once for each.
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
    /// The keys of the folders.
    within: BTreeSet<String>,
    /// There were too many folders, so they are ones further up.
    widened: bool,
    /// By their keys.
    files: BTreeMap<String, String>,
    spelling: Spelling,
}

impl Scope {
    /// `files` are paths from `root` of files that are there. Reads the disk.
    pub(super) fn new<'a>(root: &Path, files: impl Iterator<Item = &'a str>, spelling: Spelling) -> Self {
        let key = |path: &str| path_key(Path::new(path), spelling);
        let folder = std::fs::canonicalize(root).ok();
        // bkpt-code and the changes on disk name a file as the disk does,
        // which need not be how the links file spells it.
        let on_disk = |path: &str| -> Option<String> {
            let (folder, path) = (folder.as_ref()?, Path::new(path));
            let there = std::fs::canonicalize(folder.join(path)).ok()?;
            let there = there.strip_prefix(folder).ok()?.to_str()?.replace('\\', "/");
            (key(&there) == path_key(path, spelling)).then_some(there)
        };
        let files = files.filter(|path| supports_code(Path::new(path)));
        let files: BTreeMap<String, String> = files.map(|path| (key(path), on_disk(path).unwrap_or_else(|| path.to_owned()))).collect();
        let (folders, widened) = roots(files.values().map(String::as_str), MOST_ROOTS);
        Self { root: root.to_owned(), within: folders.iter().map(|folder| key(folder)).collect(), folders, widened, files, spelling }
    }

    /// The path of an indexed file from the root, with `/`.
    fn relative(&self, path: &Path) -> Option<String> {
        let (root, path) = (plain_path(&self.root), plain_path(path));
        let key = |path: &Path| path_key(path, self.spelling);
        if !key(&path).strip_prefix(key(&root).trim_end_matches('/'))?.starts_with('/') {
            return None;
        }
        let relative: PathBuf = path.components().skip(root.components().count()).collect();
        let relative = relative.to_str()?.replace('\\', "/");
        let own = key(Path::new(&relative));
        let mut around = own.match_indices('/').filter_map(|(at, _)| own.get(..at));
        let within = self.within.contains(".") || around.any(|folder| self.within.contains(folder));
        (within && supports_code(&path)).then_some(relative)
    }

    /// The path a layer shows the file `path` by.
    fn shown(&self, path: &str) -> Option<&String> {
        self.files.get(&path_key(Path::new(path), self.spelling))
    }
}

#[derive(Default)]
pub(in super::super) struct Index {
    code: Option<Arc<Code>>,
    /// Why the last run failed. It holds until one does not.
    trouble: Option<String>,
    running: bool,
    /// A layer that shows files was open or drawn.
    wanted: bool,
    scope: Arc<Scope>,
    /// What the last run was for.
    asked: Option<Arc<Scope>>,
    /// The indexed files that changed since then, unless all are read again.
    changed: BTreeSet<String>,
    again: bool,
    settling: Option<Task<()>>,
    /// The ones of them that an editor saved. They need not wait until what
    /// others write settled.
    saved: BTreeSet<String>,
    saving: Option<Task<()>>,
    wake: Option<UnboundedSender<()>>,
    following: Option<Task<()>>,
}

impl Index {
    /// What the last run that did not fail found, and whether that is how the
    /// files are now.
    pub(super) fn known(&self) -> (Option<Arc<Code>>, Stage) {
        let stage = match &self.trouble {
            Some(reason) if self.running => Stage::Failed(format!("{reason}. Trying again")),
            Some(reason) => Stage::Failed(reason.clone()),
            None if self.scope.folders.is_empty() || (self.code.is_none() && !self.wanted) => Stage::Idle,
            None if self.running || self.settling.is_some() || self.due() => Stage::Indexing,
            None => Stage::Ready,
        };
        (self.code.clone(), stage)
    }

    fn failed(&self) -> bool {
        self.trouble.is_some() && !self.running
    }

    fn moved(&self) -> bool {
        self.asked.as_ref() != Some(&self.scope)
    }

    fn due(&self) -> bool {
        self.moved() || self.again || !self.changed.is_empty() || !self.saved.is_empty()
    }

    /// Ends the process and forgets what was to do. What it found stays, and
    /// the next layer that shows files has all of it read again.
    fn stop(&mut self) {
        *self = Self { code: self.code.take(), trouble: self.trouble.take(), scope: self.scope.clone(), ..Self::default() };
    }

    /// Remembers which files changed. All are read again where that is less
    /// work.
    fn change(&mut self, paths: impl IntoIterator<Item = String>) {
        if !self.again {
            self.changed.extend(paths);
            self.again = self.changed.len() + self.saved.len() > MOST_RELOADED;
        }
        if self.again {
            self.changed.clear();
            self.saved.clear();
        }
    }

    /// Remembers that an editor saved a file.
    fn save(&mut self, path: String) {
        self.changed.remove(&path);
        if self.changed.is_empty() && !self.again {
            self.settling = None;
        }
        self.saved.insert(path);
        self.change(None);
    }

    /// The next run, when there is something to do and the files settled. A
    /// run that failed can have left anything out, so all is read again.
    fn next_run(&mut self) -> Option<Run> {
        if !self.wanted || !self.due() || self.saving.is_some() || self.scope.folders.is_empty() {
            return None;
        }
        let whole = self.again || self.moved() || self.trouble.is_some();
        if self.settling.is_some() && (whole || self.saved.is_empty()) {
            return None;
        }
        let mut changed = std::mem::take(&mut self.saved);
        if self.settling.is_none() {
            changed.append(&mut self.changed);
        }
        self.asked = Some(self.scope.clone());
        (self.again, self.running) = (false, true);
        Some(Run { scope: self.scope.clone(), changed, whole })
    }

    /// The files turned out to be as they were.
    fn found_the_same(&mut self) {
        (self.running, self.trouble) = (false, None);
    }

    fn ran(&mut self, made: Result<Code>) {
        self.running = false;
        match made {
            Ok(code) => (self.code, self.trouble) = (Some(Arc::new(code)), None),
            Err(error) => {
                log::warn!("The code index of the System Graph failed: {error:#}");
                self.trouble = Some(reason(&error));
            }
        }
    }
}

struct Run {
    scope: Arc<Scope>,
    changed: BTreeSet<String>,
    whole: bool,
}

/// What a file was when it was read.
pub(super) type Stat = (Option<SystemTime>, u64);

/// The process and what it was asked so far. It moves to the background for
/// each run.
#[derive(Default)]
struct Worker {
    client: Option<CodeClient>,
    /// A later version of a file must have a higher number.
    version: u64,
    /// The revision of the graph that was fetched last, unless a file of it
    /// was another one when its lines were read.
    revision: Option<u64>,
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
    /// Gives nothing when the graph is the one of the last run.
    async fn run(&mut self, run: &Run) -> Result<Option<Code>> {
        let mut whole = run.whole;
        if self.client.as_ref().is_none_or(|client| !client.healthy()) {
            self.client = None;
            let executable = preferences::code_executable(&preferences::path(), &run.scope.root).map_err(anyhow::Error::msg)?;
            self.client = Some(CodeClient::preview(&executable).await?);
            whole = true;
        }
        if whole {
            self.indexed = run.scope.files.values().filter_map(|path| Some((path.clone(), stat(&run.scope.root.join(path))?))).collect();
            self.index(&run.scope).await?;
        } else {
            for path in run.changed.iter().filter_map(|path| run.scope.shown(path)) {
                match stat(&run.scope.root.join(path)) {
                    Some(stat) => self.indexed.insert(path.clone(), stat),
                    None => self.indexed.remove(path),
                };
            }
            let refused = self.refused.clone();
            let revision = self.reload(&run.scope, &run.changed).await?;
            if self.revision == Some(revision) && self.refused == refused {
                return Ok(None);
            }
        }
        self.revision = None;
        let (nodes, edges, revision) = self.graph().await?;
        self.revision = Some(revision);
        Ok(Some(self.code(&run.scope, nodes, edges)))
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
            let refused = refused_folder(&error, &folders).filter(|_| folders.len() > 1);
            let Some(refused) = refused else { bail!(error) };
            folders.remove(&refused);
            self.refused.insert(refused, error);
        }
    }

    /// Gives the revision the graph has then.
    async fn reload(&mut self, scope: &Scope, changed: &BTreeSet<String>) -> Result<u64> {
        self.version += 1;
        let version = self.version;
        let reloaded = self.client()?.reload(changed.iter().cloned().collect(), version).await?;
        self.coverage = reloaded.coverage.unwrap_or_else(|| std::mem::take(&mut self.coverage));
        for shown in changed.iter().filter_map(|path| scope.shown(path)) {
            self.refused.remove(shown);
        }
        // The index left some out for a reason that still holds. Of a file no
        // layer shows, nobody would read why.
        let left_out = |reason: &str| reason.starts_with("Document is outside") || reason.starts_with("Document is ignored");
        let refused = reloaded.refused.into_iter().filter(|file| !left_out(&file.reason));
        self.refused.extend(refused.filter_map(|file| Some((scope.shown(&file.path)?.clone(), file.reason))));
        Ok(reloaded.revision)
    }

    async fn graph(&mut self) -> Result<(Vec<code::GraphNode>, Vec<code::GraphEdge>, u64)> {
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
                return Ok((nodes, edges, page.revision));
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
            let files = scope.files.values().filter(|path| *path == refused || within(path, refused));
            omitted.extend(files.map(|path| (path.clone(), reason.clone())));
        }
        let mut notes: Vec<String> = Vec::new();
        if scope.widened {
            notes.push(format!("The files lie in more than {MOST_ROOTS} folders, so the folders around them are indexed"));
        }
        notes.extend(self.refused.iter().filter(|(path, _)| scope.folders.contains(*path)).map(|(_, reason)| format!("Not indexed: {reason}")));
        Code::new(declarations, relations, omitted, scope.spelling).with_notes(notes)
    }

    /// Reads how the declarations of the files that layers show are written,
    /// and which lines they have.
    fn sign(&mut self, scope: &Scope, declarations: &mut [Declaration]) {
        let mut of_file: HashMap<&str, Vec<&mut Declaration>> = HashMap::new();
        for declared in declarations {
            if let Some(path) = scope.shown(&declared.path) {
                of_file.entry(path).or_default().push(declared);
            }
        }
        self.written.retain(|path, _| of_file.contains_key(path.as_str()));
        for (path, mut declared) in of_file {
            let file = scope.root.join(path);
            let Some(before) = stat(&file) else {
                self.revision = None;
                continue;
            };
            let kept = self.written.get(path).filter(|(of, _)| *of == before);
            if let Some((_, written)) = kept {
                for declared in declared {
                    let written = written.get(&declared.id).cloned().unwrap_or_default();
                    (declared.signature, declared.block) = (written.signature, written.block);
                }
                continue;
            }
            let Some(text) = std::fs::read(&file).log_err() else {
                self.revision = None;
                continue;
            };
            // Lines of another version of the file would stand for the wrong
            // declaration. Of a file that was refused the index has the old
            // ones.
            let read = before.0.is_some() && self.indexed.get(path) == Some(&before) && stat(&file) == Some(before);
            let same = read && !self.refused.contains_key(path);
            let text = String::from_utf8_lossy(&text);
            let lines: Vec<&str> = text.lines().collect();
            let mut written = HashMap::new();
            declared.iter_mut().for_each(|declared| declared.signature = signature(&lines, declared));
            let headers = declared.iter().filter_map(|declared| declared.header(&lines)).collect();
            let lines = Lines::new(lines, headers);
            for declared in declared {
                declared.block = lines.block((declared.first_line, declared.last_line)).filter(|_| same);
                written.insert(declared.id.clone(), Written { signature: declared.signature.clone(), block: declared.block.clone() });
            }
            if same {
                self.written.insert(path.to_owned(), (before, written));
            }
            if !read {
                self.revision = None;
            }
        }
    }
}

/// The folder an error of bkpt-code is about: it stands at the end of the
/// text or before what went wrong. A name can have spaces.
fn refused_folder(error: &str, folders: &BTreeSet<String>) -> Option<String> {
    let is = |folder: &&String| {
        let (before, after) = (error.strip_suffix(folder.as_str()), error.strip_prefix(folder.as_str()));
        before.is_some_and(|before| before.ends_with(": ")) || after.is_some_and(|after| after.starts_with(": "))
    };
    folders.iter().filter(is).max_by_key(|folder| folder.len()).cloned()
}

pub(super) fn stat(file: &Path) -> Option<Stat> {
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
        let changed: Vec<String> = paths.filter_map(|path| index.scope.relative(path)).collect();
        if !index.wanted || changed.is_empty() {
            return;
        }
        index.change(changed);
        index.settling = Some(Self::follow_code_after(SETTLED, |index| index.settling = None, cx));
        cx.notify();
    }

    /// Indexes a file again that an editor wrote to disk.
    pub(super) fn code_saved(&mut self, path: &Path, cx: &mut Context<Self>) {
        let index = &mut self.inside.index;
        let Some(path) = index.scope.relative(path).filter(|_| index.wanted) else { return };
        index.save(path);
        index.saving = Some(Self::follow_code_after(SAVED, |index| index.saving = None, cx));
        cx.notify();
    }

    fn follow_code_after(wait: Duration, waited: impl FnOnce(&mut Index) + 'static, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            this.update(cx, |this, cx| {
                waited(&mut this.inside.index);
                this.follow_code(cx);
            })
            .log_err();
        })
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

    fn set_code(&mut self, made: Result<Option<Code>>, cx: &mut Context<Self>) {
        match made.transpose() {
            Some(made) => self.inside.index.ran(made),
            None => self.inside.index.found_the_same(),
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
        let scope = Scope::new(root, ["src/a.c", "lib/deep/b.rs", "docs/a.md"].into_iter(), Spelling::default());
        assert_eq!(scope.folders, ["lib/deep", "src"].map(str::to_owned).into());
        let relative = |path: &str| scope.relative(&root.join(path));
        assert_eq!(relative("src/more/c.h").as_deref(), Some("src/more/c.h"), "also one that nothing links");
        for other in ["src/notes.md", "lib/c.rs", "srcs/a.c", "a.c"] {
            assert_eq!(relative(other), None, "{other}");
        }
        assert_eq!(scope.relative(Path::new("elsewhere/src/a.c")), None);
    }

    #[test]
    fn a_change_is_matched_with_an_indexed_file_however_its_path_is_spelled() -> Result<()> {
        let folder = tempfile::tempdir()?;
        std::fs::create_dir(folder.path().join("Src"))?;
        std::fs::write(folder.path().join("Src/Main.c"), "int a;")?;
        let of = |file: &'static str, case_sensitive| Scope::new(folder.path(), [file].into_iter(), Spelling { case_sensitive });
        let exact = of("Src/Main.c", true);
        assert_eq!(exact.relative(&folder.path().join("Src/Main.c")).and_then(|path| exact.shown(&path).cloned()).as_deref(), Some("Src/Main.c"));
        assert_eq!(exact.relative(&folder.path().join("src/main.c")), None, "another file there");
        let scope = of("Src/Main.c", !cfg!(any(windows, target_os = "macos")));
        let written = |path: &str| scope.relative(&folder.path().join(path));
        assert_eq!(written("Src/Main.c").as_deref(), Some("Src/Main.c"));
        if cfg!(any(windows, target_os = "macos")) {
            assert_eq!(of("src/main.c", false), scope, "a link spells it another way than the disk");
            assert_eq!(written("src/main.c").and_then(|path| scope.shown(&path).cloned()).as_deref(), Some("Src/Main.c"));
        } else {
            assert_eq!(written("src/main.c"), None);
        }
        Ok(())
    }

    fn index() -> Index {
        Index { scope: Arc::new(Scope::new(Path::new("p"), ["src/a.c"].into_iter(), Spelling::default())), wanted: true, ..Index::default() }
    }

    fn of(paths: std::ops::Range<usize>) -> impl Iterator<Item = String> {
        paths.map(|at| format!("src/{at}.c"))
    }

    #[test]
    fn a_run_takes_what_changed_and_the_next_one_what_changed_since() {
        let mut index = Index { wanted: false, ..index() };
        assert!(index.next_run().is_none(), "nothing asked for it");
        index.wanted = true;
        assert!(index.next_run().is_some_and(|run| run.whole));
        assert_eq!(index.known().1, Stage::Indexing);
        assert!(index.next_run().is_none());
        index.ran(Ok(Code::default()));
        index.change(["src/a.c".to_owned()]);
        assert!(index.next_run().is_some_and(|run| !run.whole && run.changed.len() == 1));
        index.ran(Ok(Code::default()));
        index.again = true;
        assert!(index.next_run().is_some_and(|run| run.whole));
        assert!(index.next_run().is_none());
        index.ran(Ok(Code::default()));
        index.change(["src/a.c".to_owned()]);
        index.stop();
        assert!(index.next_run().is_none(), "no window shows the graph");
        assert!(index.code.is_some());
        index.wanted = true;
        assert!(index.next_run().is_some_and(|run| run.whole), "nothing followed the files meanwhile");
    }

    #[test]
    fn files_that_turn_out_the_same_leave_the_code_as_it_was() {
        let mut index = index();
        index.next_run();
        index.ran(Ok(Code::default()));
        let code = index.known().0;
        index.change(["src/a.c".to_owned()]);
        assert!(index.next_run().is_some());
        index.found_the_same();
        let (same, stage) = index.known();
        assert_eq!(stage, Stage::Ready);
        assert!(code.zip(same).is_some_and(|(code, same)| Arc::ptr_eq(&code, &same)), "no layer is made again");
    }

    #[test]
    fn a_save_in_an_editor_does_not_wait_for_what_others_write() {
        let mut index = index();
        let files = |run: Option<Run>| run.map(|run| (run.whole, run.changed.into_iter().collect::<Vec<_>>()));
        let settling = || Some(Task::ready(()));
        let of = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect::<Vec<_>>();
        index.next_run();
        index.ran(Ok(Code::default()));
        index.change(of(&["built.c", "saved.c"]));
        index.settling = settling();
        index.save("saved.c".to_owned());
        index.saving = settling();
        assert!(index.next_run().is_none(), "others may be saved with it");
        index.saving = None;
        assert_eq!(files(index.next_run()), Some((false, of(&["saved.c"]))));
        index.ran(Ok(Code::default()));
        assert_eq!(index.known().1, Stage::Indexing, "the other one is still to come");
        assert!(index.next_run().is_none());
        index.settling = None;
        assert_eq!(files(index.next_run()), Some((false, of(&["built.c"]))));
        index.ran(Ok(Code::default()));

        index.change(of(&["saved.c"]));
        index.settling = settling();
        index.save("saved.c".to_owned());
        assert!(index.settling.is_none(), "nothing else is written");
        assert_eq!(files(index.next_run()), Some((false, of(&["saved.c"]))));
        index.ran(Err(anyhow!("No")));

        index.change(of(&["built.c"]));
        index.settling = settling();
        index.save("saved.c".to_owned());
        assert!(index.next_run().is_none(), "a run of all files reads that one too");
        index.settling = None;
        assert_eq!(files(index.next_run()).map(|(whole, _)| whole), Some(true));
        index.ran(Ok(Code::default()));
        (0..=MOST_RELOADED).for_each(|at| index.save(format!("{at}.c")));
        assert!(index.saved.is_empty() && index.next_run().is_some_and(|run| run.whole));
    }

    #[test]
    fn a_refused_file_shows_no_lines_of_the_text_the_index_did_not_take() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let file = folder.path().join("a.c");
        std::fs::write(&file, "int b(void)\n{\n}\n")?;
        let scope = Scope::new(folder.path(), ["a.c"].into_iter(), Spelling::default());
        let mut worker = Worker { revision: Some(7), ..Worker::default() };
        worker.indexed.extend(stat(&file).map(|stat| ("a.c".to_owned(), stat)));
        let mut block = |worker: &mut Worker| {
            let mut declarations = [Declaration {
                id: "b".to_owned(),
                name: "b".to_owned(),
                kind: Kind::Function,
                path: "a.c".to_owned(),
                first_line: 1,
                last_line: 3,
                signature: String::new(),
                block: None,
                unresolved: 0,
                indirect: 0,
            }];
            worker.sign(&scope, &mut declarations);
            let [declared] = declarations;
            declared.block
        };
        worker.refused.insert("a.c".to_owned(), "Graph limit reached".to_owned());
        assert!(block(&mut worker).is_none());
        assert_eq!(worker.revision, Some(7), "another look finds the same");
        worker.refused.clear();
        assert!(block(&mut worker).is_some());
        Ok(())
    }

    #[test]
    fn a_graph_is_fetched_again_while_a_file_is_not_the_one_that_was_indexed() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let file = folder.path().join("a.c");
        std::fs::write(&file, "int b(void);\n")?;
        let scope = Scope::new(folder.path(), ["a.c"].into_iter(), Spelling::default());
        let mut worker = Worker::default();
        let mut revision = |indexed: Option<Stat>| {
            worker.indexed = indexed.map(|stat| ("a.c".to_owned(), stat)).into_iter().collect();
            worker.revision = Some(7);
            let symbol = code::Symbol {
                id: "b".to_owned(),
                name: "b".to_owned(),
                kind: SymbolKind::Function,
                path: "a.c".to_owned(),
                start_line: 1,
                end_line: 1,
                direct_callers: 0,
                direct_dependents: 0,
                changed: false,
            };
            let boundary = code::CallBoundary::default();
            let node = code::GraphNode { symbol, snapshots: code::CURRENT, baseline_boundary: boundary.clone(), current_boundary: boundary };
            worker.code(&scope, vec![node], Vec::new());
            worker.revision
        };
        let first = stat(&file);
        assert_eq!(revision(first), Some(7));
        std::fs::write(&file, "int a, b(void);\n")?;
        assert_eq!(revision(first), None, "it was written between the index and here");
        assert_eq!(revision(stat(&file)), Some(7));
        std::fs::remove_file(&file)?;
        assert_eq!(revision(first), None);
        Ok(())
    }

    #[test]
    fn no_change_of_a_burst_is_dropped() {
        let mut index = index();
        index.next_run();
        index.ran(Ok(Code::default()));
        for _ in 0..3 {
            index.change(of(0..MOST_RELOADED));
        }
        assert!(index.next_run().is_some_and(|run| !run.whole && run.changed.len() == MOST_RELOADED), "each file counts once");
        index.change(of(0..MOST_RELOADED).chain(of(0..MOST_RELOADED + 1)));
        index.change(["src/late.c".to_owned()]);
        assert!(index.changed.is_empty(), "it keeps no list of them");
        assert!(index.next_run().is_some_and(|run| run.whole), "more than that are all read again");
        assert!(index.next_run().is_none());
    }

    #[test]
    fn declarations_are_called_current_only_when_the_last_change_is_in_them() {
        let mut index = index();
        let stage = |index: &Index| index.known().1;
        index.next_run();
        index.ran(Ok(Code::default()));
        assert_eq!(stage(&index), Stage::Ready);
        index.settling = Some(Task::ready(()));
        assert_eq!(stage(&index), Stage::Indexing, "a file changed a moment ago");
        index.change(["src/a.c".to_owned()]);
        index.settling = None;
        assert_eq!(stage(&index), Stage::Indexing);
        assert!(index.next_run().is_some());
        assert_eq!(stage(&index), Stage::Indexing);
        index.change(["src/a.c".to_owned()]);
        index.ran(Ok(Code::default()));
        assert_eq!(stage(&index), Stage::Indexing, "it changed again during the run");
        assert!(index.next_run().is_some());
        index.ran(Ok(Code::default()));
        assert_eq!(stage(&index), Stage::Ready);
        index.stop();
        index.wanted = true;
        assert_eq!((stage(&index), index.code.is_some()), (Stage::Indexing, true), "nothing followed the files while the view was closed");
        index.next_run();
        index.ran(Ok(Code::default()));
        index.scope = Arc::new(Scope::new(Path::new("p"), ["src/a.c", "lib/b.c"].into_iter(), Spelling::default()));
        assert_eq!(stage(&index), Stage::Indexing, "another folder");
    }

    #[test]
    fn a_failed_index_is_made_again_as_a_whole_and_says_so_until_one_succeeds() {
        let mut index = index();
        index.next_run();
        index.ran(Err(anyhow!("No room")));
        let failed = |text: &str| Stage::Failed(text.to_owned());
        assert_eq!((index.known().1, index.failed()), (failed("No room"), true));
        assert!(index.next_run().is_none(), "nothing changed, so it would fail again");
        index.change(["src/a.c".to_owned()]);
        assert!(index.next_run().is_some_and(|run| run.whole), "one file is not the index that failed");
        assert_eq!((index.known().1, index.failed()), (failed("No room. Trying again"), false));
        index.ran(Err(anyhow!("No room")));
        index.stop();
        assert_eq!(index.known().1, failed("No room"));
        index.wanted = true;
        assert!(index.next_run().is_some_and(|run| run.whole));
        index.ran(Ok(Code::default()));
        assert_eq!(index.known().1, Stage::Ready);
        index.change(["src/a.c".to_owned()]);
        assert!(index.next_run().is_some_and(|run| !run.whole));
    }

    #[test]
    fn the_folder_that_was_refused_is_found_by_its_whole_name() {
        let folders: BTreeSet<String> = ["src", "drivers", "third party/My Drivers", "My Drivers", "Scope"].map(str::to_owned).into();
        let of = |error: &str| refused_folder(error, &folders);
        assert_eq!(of("Scope directory is ignored or symbolic: My Drivers").as_deref(), Some("My Drivers"));
        assert_eq!(of("Scope directory is ignored or symbolic: third party/My Drivers").as_deref(), Some("third party/My Drivers"));
        assert_eq!(of("drivers: The system cannot find the path").as_deref(), Some("drivers"));
        assert_eq!(of("Scope directory is ignored or symbolic: old_src"), None);
        assert_eq!(of("Too many files in src and drivers"), None);
        assert_eq!(of("Out of memory"), None);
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
        let scope = Scope::new(folder.path(), ["a.c"].into_iter(), Spelling::default());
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
        let block = Lines::new(vec!["int a;", "int b(void)", "{", "}"], Arc::default()).block((2, 4));
        assert_eq!(signed(first), ("int b(void)".to_owned(), block.clone()));
        assert_eq!(signed(first), ("int b(void)".to_owned(), block.clone()), "as it was kept");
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
