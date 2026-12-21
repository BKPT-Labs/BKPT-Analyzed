// SPDX-License-Identifier: GPL-3.0-or-later

//! Studio publishes installers and matching sources together. Only the download
//! page is opened here, never the upstream binary replacement path.
use super::{AutoUpdateSetting, Check};
use anyhow::{Result, bail, ensure};
use gpui::{App, AppContext as _, Context, Global, SharedString, Task, WeakEntity};
use http_client::HttpClient;
use semver::Version;
use serde::Deserialize;
use settings::{Settings, SettingsStore};
use smol::io::AsyncReadExt;
use std::time::{Duration, SystemTime};
use util::ResultExt as _;
use workspace::{Toast, Workspace, notifications::NotificationId};

const DOWNLOADS: &str = "https://bkptlabs.com/analyzed#download";
const RELEASES: &str = "https://dl.bkptlabs.com/analyzed";
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_BYTES: u64 = 64 * 1024;

#[derive(Default, PartialEq)]
pub struct AvailableUpdate(Option<SharedString>);

impl Global for AvailableUpdate {}

impl AvailableUpdate {
    pub fn get(cx: &App) -> Option<(SharedString, &'static str)> {
        cx.try_global::<Self>()?
            .0
            .clone()
            .map(|version| (version, DOWNLOADS))
    }
}

#[derive(Deserialize)]
struct Manifest {
    product: String,
    version: Version,
    files: Installers,
    #[serde(default)]
    pending: Vec<String>,
}

#[derive(Deserialize)]
struct Installers {
    win: Installer,
    linux: Installer,
    mac: Option<Installer>,
}

#[derive(Deserialize)]
struct Installer {
    #[serde(flatten)]
    binary: Artifact,
    source: Artifact,
    additional: Artifact,
}

#[derive(Deserialize)]
struct Artifact {
    url: String,
    sha256: String,
}

impl Artifact {
    fn valid(&self, prefix: &str, suffix: &str) -> bool {
        self.sha256.len() == 64
            && self
                .sha256
                .bytes()
                .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
            && self.url.strip_prefix(prefix).is_some_and(|name| {
                !name.starts_with('.')
                    && name.ends_with(suffix)
                    && name
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
            })
    }
}

struct Release {
    update: Option<SharedString>,
    message: String,
}

fn release(body: &[u8], installed: Option<&str>) -> Result<Release> {
    let Manifest {
        product,
        version,
        files,
        pending,
    } = serde_json::from_slice(body)?;
    ensure!(
        product == "analyzed" && version.pre.is_empty() && version.build.is_empty(),
        "Invalid Studio release"
    );
    // The downloads page enables the links together, including matching sources.
    let pending_mac = pending == ["mac"] && files.mac.is_none();
    for (key, suffix, installer) in [
        ("win", ".exe", Some(files.win)),
        ("linux", ".AppImage", Some(files.linux)),
        ("mac", ".dmg", files.mac),
    ] {
        if key == "mac" && pending_mac {
            continue;
        }
        let prefix = format!("{RELEASES}/{version}/{key}/");
        ensure!(
            installer.is_some_and(|file| {
                file.binary.valid(&prefix, suffix)
                    && file.source.valid(&prefix, "-source.tar.gz")
                    && file.additional.valid(&prefix, "-additional-sources.zip")
            }),
            "Incomplete Studio release for {key}"
        );
    }
    let supported = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows" | "linux", "x86_64") => true,
        ("macos", "aarch64") => !pending_mac,
        _ => false,
    };
    if !supported {
        return Ok(Release {
            update: None,
            message: format!("Studio {version} has no download for this platform yet."),
        });
    }
    let Some(installed) = installed else {
        return Ok(Release {
            update: None,
            message: format!(
                "You're running a development build. The latest Studio release is {version}."
            ),
        });
    };
    let installed = Version::parse(installed)?;
    let newer = version > installed;
    let message = if newer {
        format!("Studio {version} is available. You have {installed}.")
    } else if version == installed {
        format!("Studio {installed} is up to date.")
    } else {
        format!("Studio {installed} is newer than the latest release ({version}).")
    };
    Ok(Release {
        update: newer.then(|| version.to_string().into()),
        message,
    })
}

async fn fetch(client: &dyn HttpClient, installed: Option<&str>) -> Result<Release> {
    // Match the storefront's cache-busting query when a staged release changes.
    let check = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)?
        .as_millis();
    let url = format!("{RELEASES}/latest.json?check={check}");
    let response = client.get(&url, Default::default(), false).await?;
    ensure!(
        response.status().is_success(),
        "Studio release feed returned {}",
        response.status()
    );
    let mut body = Vec::new();
    response
        .into_body()
        .take(MAX_BYTES + 1)
        .read_to_end(&mut body)
        .await?;
    ensure!(
        body.len() as u64 <= MAX_BYTES,
        "Studio release feed is too large"
    );
    release(&body, installed)
}

#[derive(Default)]
struct StudioUpdater {
    installed: Option<String>,
    polling: Option<Task<()>>,
    request: Option<Task<()>>,
    waiting: Vec<WeakEntity<Workspace>>,
}

pub fn init(installed: Option<String>, cx: &mut App) {
    let updater = cx.new(|cx| {
        let mut updater = StudioUpdater {
            installed,
            ..Default::default()
        };
        updater.configure(cx);
        cx.observe_global::<SettingsStore>(StudioUpdater::configure)
            .detach();
        updater
    });
    cx.observe_new(move |workspace: &mut Workspace, _, _| {
        let updater = updater.clone();
        workspace.register_action(move |workspace, _: &Check, _, cx| {
            workspace.show_toast(
                Toast::new(
                    NotificationId::unique::<StudioUpdater>(),
                    "Checking for Studio updates…",
                ),
                cx,
            );
            let target = cx.weak_entity();
            updater.update(cx, |updater, cx| {
                if !updater.waiting.contains(&target) {
                    updater.waiting.push(target);
                }
                updater.check(cx);
            });
        });
    })
    .detach();
}

impl StudioUpdater {
    fn configure(&mut self, cx: &mut Context<Self>) {
        if !AutoUpdateSetting::get_global(cx).0 {
            self.polling = None;
            if self.waiting.is_empty() {
                self.request = None;
            }
        } else if self.polling.is_none() && self.installed.is_some() {
            self.polling = Some(cx.spawn(async move |this, cx| {
                loop {
                    if this.update(cx, |updater, cx| updater.check(cx)).is_err() {
                        break;
                    }
                    cx.background_executor().timer(DAY).await;
                }
            }));
        }
    }

    fn check(&mut self, cx: &mut Context<Self>) {
        if self.request.is_some() {
            return;
        }
        let client = cx.http_client();
        let installed = self.installed.clone();
        let timeout = cx.background_executor().timer(Duration::from_secs(10));
        let check = cx.background_spawn(async move {
            smol::future::or(fetch(client.as_ref(), installed.as_deref()), async {
                timeout.await;
                bail!("Studio update check timed out")
            })
            .await
        });
        self.request = Some(cx.spawn(async move |this, cx| {
            let result = check.await;
            this.update(cx, |updater, cx| {
                updater.request = None;
                let message = match result {
                    Ok(release) => {
                        let update = AvailableUpdate(release.update);
                        if cx.try_global::<AvailableUpdate>() != Some(&update) {
                            cx.set_global(update);
                        }
                        release.message
                    }
                    Err(error) => {
                        log::warn!("Studio update check failed: {error:#}");
                        "Couldn't check for Studio updates. Try again or visit the download page."
                            .into()
                    }
                };
                for workspace in updater
                    .waiting
                    .drain(..)
                    .filter_map(|target| target.upgrade())
                {
                    workspace.update(cx, |workspace, cx| {
                        workspace.show_toast(
                            Toast::new(NotificationId::unique::<StudioUpdater>(), message.clone())
                                .on_click("Open Downloads", |_, cx| cx.open_url(DOWNLOADS)),
                            cx,
                        );
                    });
                }
            })
            .log_err();
        }));
    }
}
