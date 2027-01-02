// SPDX-License-Identifier: GPL-3.0-or-later
//! Editable configuration draft. Reading or saving a draft never touches a probe.
use crate::{live::parse_address, workspace::button};
use bkpt_debug_model::config::{CoreConfig, CoreRole, Extra, ImageConfig, ImageId, ImageTarget};
use bkpt_debug_runtime::{config::*, discovery::TargetCpu};
use gpui::{prelude::*, *};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{button::Button, menu::{DropdownMenu, PopupMenuItem}, Sizable};
use util::ResultExt;
use va_gpui_kit::theme::{current_palette, sp, Palette};

#[derive(Clone)]
enum Field {
    Architecture,
    Board,
    ProbeKind,
    Serial,
    Speed,
    Endpoint(CoreRole),
    Cpuid(CoreRole),
    Image(CoreRole, ImageId),
    ImageLabel(CoreRole, ImageId),
    Label(CoreRole),
    Svd(CoreRole),
}
enum FileAction {
    Replace(Field),
    AddImage(CoreRole),
    AddCore,
}
struct Entry {
    field: Field,
    label: String,
    input: Entity<InputState>,
}
pub(crate) struct SetupForm {
    setup: Setup,
    entries: Vec<Entry>,
    error: Option<String>,
    advanced: bool,
    browsing: bool,
    reserved_images: std::collections::BTreeSet<ImageTarget>,
    expanded_images: std::collections::BTreeSet<(CoreRole, ImageId)>,
    _subscriptions: Vec<Subscription>,
}
impl SetupForm {
    pub fn reserve_build_images(&mut self, targets: std::collections::BTreeSet<ImageTarget>) {
        self.reserved_images = targets;
    }

    pub fn show_advanced(&mut self, cx: &mut Context<Self>) {
        self.advanced = true;
        cx.notify();
    }
    #[cfg(feature = "automation")]
    pub fn automate(&mut self, request: &serde_json::Value, window: &mut Window, cx: &mut Context<Self>) -> Result<serde_json::Value, String> {
        if let Some(label) = request["field"].as_str() {
            let entry = self.entries.iter().find(|entry| entry.label == label).ok_or("Unknown form field")?;
            if let Some(value) = request["value"].as_str() {
                entry.input.update(cx, |input, cx| input.set_value(value.to_owned(), window, cx));
            }
        }
        Ok(serde_json::json!(self.entries.iter().map(|entry| serde_json::json!({"label":entry.label,"value":entry.input.read(cx).value()})).collect::<Vec<_>>()))
    }

    pub fn new(setup: Setup, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let h = &setup.local.hardware;
        let mut values = vec![
            (
                Field::Architecture,
                "Architecture ID (blank for Toolkit default)".into(),
                h.architecture.clone(),
            ),
            (
                Field::Board,
                "Board adapter ID (blank for Toolkit detection)".into(),
                h.board.clone(),
            ),
            (
                Field::ProbeKind,
                "Probe backend ID".into(),
                h.probe_kind.clone(),
            ),
            (Field::Serial, "Probe serial".into(), h.serial.clone()),
            (
                Field::Speed,
                "Probe speed (kHz, blank for default)".into(),
                h.speed_khz.map(|s| s.to_string()).unwrap_or_default(),
            ),
        ];
        for core in &setup.session.cores {
            let binding = setup
                .local
                .cores
                .get(&core.role)
                .cloned()
                .unwrap_or_default();
            values.push((Field::Svd(core.role.clone()), format!("{} · SVD on this OS", core.role.0), binding.svd.clone().unwrap_or_default()));
            values.push((
                Field::Label(core.role.clone()),
                format!("{} · display name", core.role.0),
                core.label.clone(),
            ));
            values.push((
                Field::Endpoint(core.role.clone()),
                format!("{} · discovered endpoint", core.role.0),
                binding.endpoint.unwrap_or_default(),
            ));
            values.push((
                Field::Cpuid(core.role.clone()),
                format!(
                    "{} · CPUID from scan (required for AP endpoints)",
                    core.role.0
                ),
                binding
                    .cpuid
                    .map(|n| format!("0x{n:08x}"))
                    .unwrap_or_default(),
            ));
            for image in &core.images {
                let elf = binding.image_paths.get(&image.id).unwrap_or(&image.elf);
                values.push((Field::ImageLabel(core.role.clone(), image.id.clone()),
                    format!("{} / {} · image name", core.role.0, image.id.0),
                    image.extra.get("label").and_then(serde_json::Value::as_str).unwrap_or(&image.id.0).to_owned()));
                values.push((
                    Field::Image(core.role.clone(), image.id.clone()),
                    format!(
                        "{} / {} · ELF on this OS{}",
                        core.role.0,
                        image.id.0,
                        if image.id == core.primary_image {
                            " · primary"
                        } else {
                            ""
                        }
                    ),
                    if elf.starts_with("bkpt-build:") { String::new() } else { elf.clone() },
                ));
            }
        }
        let mut subscriptions = vec![];
        let entries = values
            .into_iter()
            .map(|(field, label, value)| {
                let placeholder = if matches!(field, Field::Image(_, _)) { "Build this image or choose its ELF on this computer" } else { "" };
                let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).default_value(value));
                if matches!(field, Field::Architecture | Field::ProbeKind | Field::ImageLabel(..)) {
                    subscriptions
                        .push(cx.subscribe(&input, |_, _, _: &InputEvent, cx| cx.notify()));
                }
                Entry {
                    field,
                    label,
                    input,
                }
            })
            .collect();
        Self {
            setup,
            entries,
            error: None,
            advanced: false,
            browsing: false,
            reserved_images: Default::default(),
            expanded_images: Default::default(),
            _subscriptions: subscriptions,
        }
    }
    pub fn draft(&self, cx: &App) -> Result<Setup, String> {
        let mut setup = self.setup.clone();
        for entry in &self.entries {
            let value = entry.input.read(cx).value().trim().to_string();
            let h = &mut setup.local.hardware;
            match &entry.field {
                Field::ImageLabel(role, image) => {
                    if let Some(image) = setup.session.cores.iter_mut().find(|core| &core.role == role)
                        .and_then(|core| core.images.iter_mut().find(|entry| &entry.id == image)) {
                        if value.is_empty() { image.extra.remove("label"); }
                        else { image.extra.insert("label".into(), value.into()); }
                    }
                }
                Field::Architecture => h.architecture = value,
                Field::Board => h.board = value,
                Field::ProbeKind => h.probe_kind = value,
                Field::Serial => h.serial = value,
                Field::Speed => {
                    h.speed_khz = if value.is_empty() {
                        None
                    } else {
                        Some(
                            value
                                .parse()
                                .map_err(|_| "Probe speed must be an integer in kHz")?,
                        )
                    }
                }
                Field::Svd(role) => {
                    setup.local.cores.entry(role.clone()).or_default().svd = (!value.is_empty()).then_some(value);
                }
                Field::Endpoint(role) => {
                    setup.local.cores.entry(role.clone()).or_default().endpoint =
                        (!value.is_empty()).then_some(value)
                }
                Field::Cpuid(role) => {
                    setup.local.cores.entry(role.clone()).or_default().cpuid = if value.is_empty() {
                        None
                    } else {
                        Some(
                            u32::try_from(parse_address(&value)?)
                                .map_err(|_| "Cortex-M CPUID must fit in 32 bits")?,
                        )
                    }
                }
                Field::Image(role, image) => {
                    let previous = setup.local.cores.get(role).and_then(|core| core.image_paths.get(image)).cloned().or_else(|| setup.session.core(role).and_then(|core| core.images.iter().find(|entry| &entry.id == image).map(|entry| entry.elf.clone())));
                    if value.is_empty() {
                        if previous.as_deref().is_some_and(|path| !path.is_empty() && !path.starts_with("bkpt-build:")) {
                            clear_firmware(&mut setup, role, image)?;
                        }
                    } else if previous.as_ref() != Some(&value) {
                        set_manual_firmware(&mut setup, role, image, value)?;
                    }
                }
                Field::Label(role) => {
                    setup
                        .session
                        .cores
                        .iter_mut()
                        .find(|c| &c.role == role)
                        .expect("form core")
                        .label = value
                }
            }
        }
        setup.effective_config()?;
        Ok(setup)
    }
    fn image_name(&self, role: &CoreRole, image: &ImageId, cx: &App) -> String {
        self.entries.iter().find(|entry| matches!(&entry.field, Field::ImageLabel(entry_role, entry_image) if entry_role == role && entry_image == image))
            .map(|entry| entry.input.read(cx).value().to_string()).filter(|label| !label.trim().is_empty()).unwrap_or_else(|| image.0.clone())
    }

    fn rebuild(&mut self, setup: Setup, window: &mut Window, cx: &mut Context<Self>) {
        let advanced = self.advanced;
        let reserved = self.reserved_images.clone();
        let expanded = self.expanded_images.clone();
        *self = Self::new(setup, window, cx);
        self.advanced = advanced;
        self.reserved_images = reserved;
        self.expanded_images = expanded;
    }

    fn choose_file(&mut self, action: FileAction, window: &mut Window, cx: &mut Context<Self>) {
        if self.browsing { return; }
        self.browsing = true;
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true, directories: false, multiple: false,
            prompt: Some(if matches!(action, FileAction::Replace(Field::Svd(_))) {
                "Choose peripheral register description (SVD)"
            } else { "Choose firmware ELF" }.into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = receiver.await;
            this.update_in(cx, |this, window, cx| {
                this.browsing = false;
                match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.first() {
                            let path = path.strip_prefix(&this.setup.root).unwrap_or(path).display().to_string();
                            if let Err(error) = this.apply_file(action, path, window, cx) { this.error = Some(error); }
                        }
                    }
                    Ok(Ok(None)) => {},
                    Ok(Err(error)) => this.error = Some(format!("Could not choose file: {error}")),
                    Err(error) => this.error = Some(format!("File chooser closed: {error}")),
                }
                cx.notify();
            }).log_err();
        }).detach();
    }

    fn apply_file(&mut self, action: FileAction, path: String, window: &mut Window, cx: &mut Context<Self>) -> Result<(), String> {
        if let FileAction::Replace(field) = action {
            let entry = self.entries.iter().find(|entry| match (&entry.field, &field) {
                (Field::Image(role, image), Field::Image(other_role, other_image)) => role == other_role && image == other_image,
                (Field::Svd(role), Field::Svd(other_role)) => role == other_role,
                _ => false,
            }).ok_or("This file entry no longer exists")?;
            if let Field::Image(role, image) = &field {
                // Browsing to the draft's default path is an explicit selection too.
                if self.setup.has_draft_firmware() {
                    set_manual_firmware(&mut self.setup, role, image, path.clone())?;
                }
            }
            entry.input.update(cx, |input, cx| input.set_value(path, window, cx));
            return Ok(());
        }
        let mut setup = self.draft(cx)?;
        let role = match action {
            FileAction::AddCore => {
                let label = next_core_label(&setup);
                push_core(&mut setup, &self.reserved_images, label)?
            }
            FileAction::AddImage(role) => role,
            FileAction::Replace(_) => return Err("Unsupported file field".into()),
        };
        let core = setup.session.cores.iter_mut().find(|core| core.role == role).ok_or("CPU no longer exists")?;
        if core.images.len() >= 16 { return Err("At most 16 firmware images per CPU".into()); }
        let image_id = next_image_id(core, &self.reserved_images)?;
        let mut extra = Extra::new();
        extra.insert("label".into(), path.rsplit(['/', '\\']).next().unwrap_or(&path).into());
        extra.insert("bkptManualWithBuild".into(), true.into());
        core.images.push(ImageConfig { id: image_id.clone(), elf: format!("bkpt-build:{}/{}", role.0, image_id.0), extra });
        setup.local.cores.entry(role).or_default().image_paths.insert(image_id, path);
        setup.effective_config()?;
        self.rebuild(setup, window, cx);
        Ok(())
    }

    fn remove(&mut self, role: &CoreRole, image: Option<&ImageId>, window: &mut Window, cx: &mut Context<Self>) {
        let result = self.draft(cx).and_then(|mut setup| {
            remove_firmware(&mut setup, role, image)?;
            Ok(setup)
        });
        match result {
            Ok(setup) => self.rebuild(setup, window, cx),
            Err(error) => self.error = Some(error),
        }
        cx.notify();
    }

    fn field(entry: &Entry, label: impl Into<SharedString>, p: &Palette) -> Div {
        div().flex().flex_col().gap(sp(3.))
            .child(div().text_color(p.text_dim).child(label.into()))
            .child(Input::new(&entry.input))
    }
}

fn next_core_role(setup: &Setup, reserved: &std::collections::BTreeSet<ImageTarget>) -> Result<CoreRole, String> {
    (1..=1024).map(|number| CoreRole(format!("core-{number}")))
        .find(|role| setup.session.core(role).is_none() && !reserved.iter().any(|target| &target.core_role == role))
        .ok_or_else(|| "No unused CPU identifier available".into())
}

fn next_core_label(setup: &Setup) -> String {
    let taken = |label: &String| setup.session.cores.iter().any(|core| &core.label == label);
    (setup.session.cores.len() + 1..).map(|number| format!("CPU {number}")).find(|label| !taken(label)).unwrap_or_default()
}

fn push_core(setup: &mut Setup, reserved: &std::collections::BTreeSet<ImageTarget>, label: String) -> Result<CoreRole, String> {
    let role = next_core_role(setup, reserved)?;
    setup.session.cores.push(CoreConfig { role: role.clone(), label, images: Vec::new(), primary_image: "app".into(), run_to: None, extra: Extra::new() });
    Ok(role)
}

/// The first CPU of a new project, as long as nobody has given it firmware.
pub(crate) fn placeholder_core(setup: &Setup) -> Option<&CoreRole> {
    setup.session.cores.first().filter(|_| setup.has_draft_firmware()).map(|core| &core.role)
}

/// The same, as long as it has no CPU either.
pub(crate) fn untouched_core(setup: &Setup) -> Option<&CoreRole> {
    placeholder_core(setup).filter(|_| setup.local.cores.values().all(|binding| binding.endpoint.is_none()))
}

/// Gives firmware to a CPU that the project does not use yet. `cpu` is the one that Toolkit
/// reports, or `None` for one that no scan has named. `twins` says that another CPU of the
/// target has the same name.
pub(crate) fn add_cpu_firmware(
    setup: &mut Setup, reserved: &std::collections::BTreeSet<ImageTarget>, cpu: Option<(&TargetCpu, bool)>, path: String,
) -> Result<CoreRole, String> {
    let label = match cpu {
        Some((cpu, twins)) if twins || setup.session.cores.iter().any(|core| core.label == cpu.name) => cpu.title(),
        Some((cpu, _)) => cpu.name.clone(),
        None => next_core_label(setup),
    };
    let role = match untouched_core(setup).cloned().filter(|_| cpu.is_some()) {
        Some(role) => {
            let core = setup.session.cores.iter_mut().find(|core| core.role == role).ok_or("CPU no longer exists")?;
            core.label = label;
            role
        }
        None => {
            let role = push_core(setup, reserved, label)?;
            let core = setup.session.cores.iter_mut().find(|core| core.role == role).ok_or("CPU no longer exists")?;
            // Another computer has its own file. It gets this path as the one to look for.
            let inside = !std::path::Path::new(&path).is_absolute();
            let elf = if inside { path.replace('\\', "/") } else { format!("bkpt-build:{}/app", role.0) };
            core.images.push(ImageConfig { id: "app".into(), elf, extra: Extra::new() });
            role
        }
    };
    set_manual_firmware(setup, &role, &"app".into(), path)?;
    if let Some((cpu, _)) = cpu {
        let binding = setup.local.cores.entry(role.clone()).or_default();
        binding.endpoint = Some(cpu.core_id.clone());
        binding.cpuid = cpu.cpuid;
    }
    setup.effective_config()?;
    Ok(role)
}

fn next_image_id(core: &CoreConfig, reserved: &std::collections::BTreeSet<ImageTarget>) -> Result<ImageId, String> {
    let candidates = std::iter::once(ImageId::from("app")).chain((1..=1024).map(|number| ImageId(format!("image-{number}"))));
    candidates.into_iter().find(|id| !core.images.iter().any(|image| &image.id == id)
        && !reserved.contains(&ImageTarget { core_role: core.role.clone(), image_id: id.clone() }))
        .ok_or_else(|| "No unused firmware identifier available".into())
}

pub(crate) fn clear_firmware(setup: &mut Setup, role: &CoreRole, image: &ImageId) -> Result<(), String> {
    set_manual_firmware(setup, role, image, format!("bkpt-build:{}/{}", role.0, image.0))
}

fn set_manual_firmware(setup: &mut Setup, role: &CoreRole, image: &ImageId, path: String) -> Result<(), String> {
    let entry = setup.session.cores.iter_mut().find(|core| &core.role == role)
        .and_then(|core| core.images.iter_mut().find(|entry| &entry.id == image))
        .ok_or("Unknown core or image")?;
    entry.extra.remove("bkptBuildManaged");
    entry.extra.insert("bkptManualWithBuild".into(), true.into());
    setup.local.cores.entry(role.clone()).or_default().image_paths.insert(image.clone(), path);
    Ok(())
}

/// Every save puts a core of the build configuration back.
pub(crate) fn build_owns(core: &CoreConfig) -> bool {
    core.extra.contains_key("bkptBuildLabel")
}

pub(crate) fn remove_firmware(setup: &mut Setup, role: &CoreRole, image: Option<&ImageId>) -> Result<(), String> {
    if let Some(image_id) = image {
        let core = setup.session.cores.iter_mut().find(|core| &core.role == role).ok_or("CPU no longer exists")?;
        if core.images.len() <= 1 { return Err("Keep one firmware image for this CPU, or remove the CPU configuration".into()); }
        if !core.images.iter().any(|image| &image.id == image_id) { return Err("Firmware no longer exists".into()); }
        core.images.retain(|image| &image.id != image_id);
        if &core.primary_image == image_id {
            core.primary_image = core.images.first().ok_or("CPU needs a firmware image")?.id.clone();
        }
        if core.run_to.as_ref().is_some_and(|run_to| &run_to.image_id == image_id) { core.run_to = None; }
        if let Some(binding) = setup.local.cores.get_mut(role) { binding.image_paths.remove(image_id); }
    } else {
        if setup.session.cores.len() <= 1 { return Err("Keep at least one CPU configuration".into()); }
        let core = setup.session.core(role).ok_or("CPU no longer exists")?;
        if build_owns(core) {
            return Err(format!("{} is a CPU of this project's build, so it comes back with every save. To debug without it, choose the other CPUs under Cores.", core.label));
        }
        setup.session.cores.retain(|core| &core.role != role);
        setup.local.cores.remove(role);
    }
    for breakpoint in &mut setup.session.breakpoints {
        breakpoint.targets.retain(|target| &target.core_role != role || image.is_some_and(|image| &target.image_id != image));
        breakpoint.conditions.retain(|key, _| {
            if let Some(image) = image { key != &format!("{}/{}", role.0, image.0) }
            else { !key.starts_with(&format!("{}/", role.0)) }
        });
    }
    setup.session.breakpoints.retain(|breakpoint| !breakpoint.targets.is_empty());
    setup.effective_config()?;
    Ok(())
}

impl Render for SetupForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = current_palette(cx);
        let architecture = self.entries.iter().find(|entry| matches!(entry.field, Field::Architecture)).map(|entry| entry.input.read(cx).value().to_string()).unwrap_or_default();
        let mut body = div().flex().flex_col().gap(sp(14.)).text_size(sp(11.5))
            .child(div().font_weight(FontWeight::SEMIBOLD).child("Firmware & peripherals"))
            .child(div().text_color(p.text_dim).child("Choose the ELF files for each CPU. Save applies these settings; it does not connect or program the device."));
        if self.advanced {
            body = body.child(div().font_weight(FontWeight::SEMIBOLD).child("Advanced probe settings"));
            for entry in &self.entries {
                if matches!(entry.field, Field::Architecture | Field::Board | Field::ProbeKind | Field::Serial | Field::Speed) {
                    body = body.child(Self::field(entry, entry.label.clone(), &p));
                }
            }
        }
        for core in &self.setup.session.cores {
            let mut card = div().flex().flex_col().gap(sp(10.)).border_1().border_color(p.border).rounded(sp(4.)).p(sp(10.))
                .child(div().font_weight(FontWeight::SEMIBOLD).child(core.label.clone()));
            for image in &core.images {
                let Some(entry) = self.entries.iter().find(|entry| matches!(&entry.field, Field::Image(role, id) if role == &core.role && id == &image.id)) else { continue; };
                let display_name = self.image_name(&core.role, &image.id, cx);
                let mut row = div().flex().flex_col().gap(sp(4.)).border_t_1().border_color(p.border).pt(sp(8.))
                    .child(Self::field(entry, if core.images.len() == 1 { "Firmware ELF".into() } else { format!("{display_name} · firmware ELF") }, &p));
                let field = entry.field.clone();
                let mut actions = div().flex().flex_wrap().gap(sp(6.)).child(button(SharedString::from(format!("browse-{}-{}", core.role.0, image.id.0)), "Browse…", &p)
                    .on_click(cx.listener(move |this, _, window, cx| this.choose_file(FileAction::Replace(field.clone()), window, cx))));
                if core.images.len() > 1 {
                    let role = core.role.clone(); let image_id = image.id.clone();
                    actions = actions.child(button(SharedString::from(format!("remove-image-{}-{}", role.0, image_id.0)), "Remove image", &p)
                        .on_click(cx.listener(move |this, _, window, cx| this.remove(&role, Some(&image_id), window, cx))));
                }
                row = row.child(actions);
                let options_key = (core.role.clone(), image.id.clone());
                let options_open = self.expanded_images.contains(&options_key);
                let security = image.extra.get("security").and_then(serde_json::Value::as_str).unwrap_or("unspecified");
                let show_options = self.advanced || core.images.len() > 1 || security != "unspecified";
                if !show_options {
                    row = row.child(button(SharedString::from(format!("image-options-{}-{}", core.role.0, image.id.0)), if options_open { "Hide image options" } else { "Image name & security…" }, &p)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.expanded_images.remove(&options_key) { this.expanded_images.insert(options_key.clone()); }
                            cx.notify();
                        })));
                }
                if show_options || options_open {
                    if let Some(entry) = self.entries.iter().find(|entry| matches!(&entry.field, Field::ImageLabel(role, id) if role == &core.role && id == &image.id)) {
                        row = row.child(Self::field(entry, "Image name", &p));
                    }
                    let label = match security { "secure" => "Security: Secure", "non_secure" => "Security: Non-secure", _ => "Security: Not specified" };
                    let selected = security.to_owned(); let role = core.role.clone(); let image_id = image.id.clone(); let weak = cx.weak_entity();
                    row = row.child(Button::new(SharedString::from(format!("image-security-{}-{}", role.0, image_id.0))).small().outline().label(label).dropdown_caret(true)
                        .dropdown_menu(move |mut menu, _, _| {
                            for (value, label) in [("unspecified", "Not specified"), ("secure", "Secure"), ("non_secure", "Non-secure")] {
                                let weak = weak.clone(); let role = role.clone(); let image_id = image_id.clone();
                                menu = menu.item(PopupMenuItem::new(label).checked(selected == value).on_click(move |_, _, cx| {
                                    weak.update(cx, |this, cx| {
                                        if let Some(image) = this.setup.session.cores.iter_mut().find(|core| core.role == role).and_then(|core| core.images.iter_mut().find(|image| image.id == image_id)) {
                                            image.extra.insert("security".into(), value.into()); cx.notify();
                                        }
                                    }).log_err();
                                }));
                            }
                            menu
                        }));
                }
                card = card.child(row);
            }
            let role = core.role.clone();
            card = card.child(button(SharedString::from(format!("add-image-{}", role.0)), "Add firmware image…", &p)
                .on_click(cx.listener(move |this, _, window, cx| this.choose_file(FileAction::AddImage(role.clone()), window, cx))))
                .child(div().text_color(p.text_dim).child("For example, a bootloader or secure/non-secure firmware on this CPU."));
            if core.images.len() > 1 {
                card = card.child(div().text_color(p.text_dim).child("Removing an image also removes its saved breakpoints and run-to destination. Cancel keeps the saved setup."));
                let primary = core.primary_image.clone(); let role = core.role.clone(); let weak = cx.weak_entity();
                let images = core.images.iter().map(|image| (image.id.clone(), self.image_name(&core.role, &image.id, cx))).collect::<Vec<_>>();
                let label = images.iter().find(|(id, _)| id == &primary).map(|(_, label)| label.clone()).unwrap_or_default();
                card = card.child(Button::new(SharedString::from(format!("primary-{}", role.0))).small().outline().label(format!("Default symbols: {label}")).dropdown_caret(true)
                    .dropdown_menu(move |mut menu, _, _| {
                        for (image_id, label) in &images {
                            let weak = weak.clone(); let role = role.clone(); let image_id = image_id.clone();
                            menu = menu.item(PopupMenuItem::new(label.clone()).checked(image_id == primary).on_click(move |_, _, cx| {
                                weak.update(cx, |this, cx| {
                                    if let Some(core) = this.setup.session.cores.iter_mut().find(|core| core.role == role) { core.primary_image = image_id.clone(); cx.notify(); }
                                }).log_err();
                            }));
                        }
                        menu
                    })).child(div().text_color(p.text_dim).child("Choose the default image for symbol browsing. Each image keeps its own breakpoints and security setting."));
            }
            if let Some(entry) = self.entries.iter().find(|entry| matches!(&entry.field, Field::Svd(role) if role == &core.role)) {
                let field = entry.field.clone();
                card = card.child(Self::field(entry, "Peripheral register descriptions (SVD, optional)", &p))
                    .child(button(SharedString::from(format!("browse-svd-{}", core.role.0)), "Choose SVD…", &p)
                        .on_click(cx.listener(move |this, _, window, cx| this.choose_file(FileAction::Replace(field.clone()), window, cx))));
            }
            if self.advanced {
                for entry in &self.entries {
                    let label = match &entry.field {
                        Field::Label(role) if role == &core.role => Some("Display name"),
                        Field::Endpoint(role) if role == &core.role => Some("Debug connection override (normally discovered automatically)"),
                        Field::Cpuid(role) if role == &core.role && matches!(architecture.as_str(), "" | "cortex-m") => Some("Expected CPU ID (from device scan)"),
                        _ => None,
                    };
                    if let Some(label) = label { card = card.child(Self::field(entry, label, &p)); }
                }
                if self.setup.session.cores.len() > 1 {
                    let role = core.role.clone();
                    card = card.child(button(SharedString::from(format!("remove-core-{}", role.0)), "Remove CPU configuration", &p)
                        .on_click(cx.listener(move |this, _, window, cx| this.remove(&role, None, window, cx))));
                }
            }
            body = body.child(card);
        }
        let leave_halted = self.setup.local.hardware.leave_halted; let weak = cx.weak_entity();
        body = body.child(Button::new("after-close").small().outline()
            .label(if leave_halted { "On disconnect: leave CPUs halted" } else { "On disconnect: run CPUs" }).dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                for (value, label) in [(true, "Leave CPUs halted"), (false, "Run CPUs")] {
                    let weak = weak.clone();
                    menu = menu.item(PopupMenuItem::new(label).checked(leave_halted == value).on_click(move |_, _, cx| {
                        weak.update(cx, |this, cx| { this.setup.local.hardware.leave_halted = value; cx.notify(); }).log_err();
                    }));
                }
                menu
            }));
        body = body.child(button("advanced-targets", if self.advanced { "Hide advanced settings" } else { "Advanced hardware settings…" }, &p)
            .on_click(cx.listener(|this, _, _, cx| { this.advanced = !this.advanced; cx.notify(); })));
        if self.advanced {
            body = body.child(div().text_color(p.text_dim).child("Use connection overrides only for hardware that automatic setup cannot resolve. Removing a CPU or image also removes its saved breakpoints and run-to destination."));
            body = body.child(button("add-core", "Add another CPU configuration…", &p)
                .on_click(cx.listener(|this, _, window, cx| this.choose_file(FileAction::AddCore, window, cx))))
                .child(div().text_color(p.text_dim).child("Choose its firmware first, then select its discovered CPU after saving. This does not discover hardware."));
        }
        if let Some(error) = &self.error { body = body.child(div().text_color(p.err).child(error.clone())); }
        body
    }
}

#[cfg(test)]
mod tests {
    use super::{next_core_role, next_image_id, remove_firmware, CoreBinding, CoreRole, Extra, ImageConfig, ImageId, Setup};
    use bkpt_debug_model::config::{ImageTarget, RunTo, SourceBreakpoint};

    fn two_images() -> Setup {
        let mut setup = Setup::draft(std::env::temp_dir());
        let core = &mut setup.session.cores[0];
        core.images.push(ImageConfig { id: "boot".into(), elf: "boot.elf".into(), extra: Extra::new() });
        core.primary_image = "boot".into();
        core.run_to = Some(RunTo { image_id: "boot".into(), symbol: "boot_main".into(), extra: Extra::new() });
        let role = core.role.clone();
        setup.local.cores.entry(role.clone()).or_default().image_paths.insert("boot".into(), "local/boot.elf".into());
        setup.session.breakpoints.push(SourceBreakpoint {
            id: "shared".into(), source: "main.c".into(), line: 12,
            conditions: [(format!("{}/boot", role.0), "boot_ready".into()), (format!("{}/app", role.0), "app_ready".into())].into(),
            targets: vec![ImageTarget { core_role: role.clone(), image_id: "boot".into() }, ImageTarget { core_role: role, image_id: "app".into() }],
            extra: Extra::new(),
        });
        setup
    }

    #[test]
    fn manual_firmware_never_claims_a_pending_build_identity() {
        let setup = two_images();
        let reserved = [
            ImageTarget { core_role: "core-1".into(), image_id: "app".into() },
            ImageTarget { core_role: "application".into(), image_id: "image-1".into() },
        ].into();
        assert_eq!(next_core_role(&setup, &reserved).unwrap(), CoreRole::from("core-2"));
        assert_eq!(next_image_id(&setup.session.cores[0], &reserved).unwrap(), ImageId::from("image-2"));
    }

    #[test]
    fn removing_image_preserves_other_breakpoints_and_clears_its_run_to() {
        let mut setup = two_images();
        let role = setup.session.cores[0].role.clone();
        remove_firmware(&mut setup, &role, Some(&"boot".into())).unwrap();
        let core = setup.session.core(&role).unwrap();
        assert_eq!(core.primary_image, ImageId::from("app"));
        assert!(core.run_to.is_none());
        assert!(!setup.local.cores[&role].image_paths.contains_key(&"boot".into()));
        let breakpoint = &setup.session.breakpoints[0];
        assert_eq!(breakpoint.targets.len(), 1);
        assert_eq!(breakpoint.targets[0].image_id, ImageId::from("app"));
        assert_eq!(breakpoint.conditions.len(), 1);
        assert_eq!(breakpoint.conditions[&format!("{}/app", role.0)], "app_ready");
        let saved = setup.clone();
        assert!(remove_firmware(&mut setup, &role, Some(&"app".into())).is_err());
        assert_eq!(setup, saved);
        assert!(remove_firmware(&mut setup, &role, None).is_err());
        assert_eq!(setup, saved);
    }

    #[test]
    fn removing_cpu_keeps_other_cpu_identity_files_and_shared_breakpoint() {
        let mut setup = two_images();
        let role = setup.session.cores[0].role.clone();
        let mut worker = setup.session.cores[0].clone();
        worker.role = "worker".into();
        setup.session.cores.push(worker.clone());
        setup.local.cores.insert(worker.role.clone(), CoreBinding { endpoint: Some("hart:7".into()), svd: Some("worker.svd".into()), ..Default::default() });
        setup.session.breakpoints[0].targets.push(ImageTarget { core_role: worker.role.clone(), image_id: "app".into() });
        setup.session.breakpoints[0].conditions.insert("worker/app".into(), "worker_ready".into());
        let binding = setup.local.cores[&worker.role].clone();
        remove_firmware(&mut setup, &role, None).unwrap();
        assert_eq!(setup.session.cores, vec![worker.clone()]);
        assert_eq!(setup.local.cores.len(), 1);
        assert_eq!(setup.local.cores[&worker.role], binding);
        assert_eq!(setup.session.breakpoints[0].targets.len(), 1);
        assert_eq!(setup.session.breakpoints[0].targets[0].core_role, worker.role);
        assert_eq!(setup.session.breakpoints[0].conditions.len(), 1);
        setup.effective_config().unwrap();
    }
}
