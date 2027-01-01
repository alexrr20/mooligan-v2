//! Keeps the app itself up to date, from the releases on GitHub.
//!
//! A new version is downloaded in the background while the app is open. It's
//! installed when the user restarts for it, or else the next time the app is
//! opened: nothing restarts on its own. What goes wrong is only told on the
//! settings page.
//!
//! [Velopack](https://docs.velopack.io) does the work, behind [`Source`]. It
//! only does for what its installer or package put there: other builds
//! (`cargo run`) have no [`Updates`], and contact nobody.

use std::ffi::OsString;
use std::fs::{File, TryLockError};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui_kit::component::Disableable as _;
use gpui_kit::component::button::Button;
use gpui_kit::{App, AppContext as _, Context, Entity, Global, SharedString, Task, Window};
use scrollrack_core::dirs;
use velopack::bundle::Manifest;
use velopack::download::{download_url_as_string, download_url_to_file};
use velopack::sources::{AutoSource, NoneSource, UpdateSource};
use velopack::{
    HttpHeader, HttpOptions, UpdateCheck, UpdateManager, VelopackApp, VelopackAsset,
    VelopackAssetFeed,
};

use crate::catalog::guard;
use crate::preferences::Preferences;
use crate::ui;
use crate::user_data::{run, run_in};

/// Look for a new version this long after the start: the app has other things
/// to load first.
const START_DELAY: Duration = Duration::from_secs(15);
/// Then this often.
const INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
/// And this often after something went wrong, or while this version is too old
/// to sync.
const SOON: Duration = Duration::from_secs(60 * 60);

// ---------------------------------------------------------------------------
// Where updates come from

/// How far looking for an update is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Checking,
    /// In percent.
    Downloading(u8),
}

/// Finds updates and installs them. All of it blocks.
pub trait Source: Send + Sync {
    /// The version that was downloaded and only has to be installed.
    fn waiting(&self) -> Option<String>;

    /// Look for a newer version, and download it if there is one. The version
    /// that's [`Self::waiting`] afterwards.
    fn fetch(&self, stage: &mut dyn FnMut(Stage)) -> Result<Option<String>, String>;

    /// Have the waiting version installed once the app has quit, and opened.
    fn install(&self) -> Result<(), String>;
}

/// The first thing the app does. The installer and the updater start it with
/// arguments of their own, and then it ends here.
///
/// `None` if this copy can't be updated.
pub fn start() -> Option<Installed> {
    let theirs = std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg.to_string_lossy().starts_with("--veloapp-"));
    if theirs || UpdateManager::new(NoneSource {}, None, None).is_err() {
        VelopackApp::build().run();
        return None;
    }
    let lock = dirs::default_catalog().with_file_name("app-lock");
    Some(Installed(Copies::open(&lock)))
}

/// An app that Velopack put where it is.
pub struct Installed(Copies);

impl Installed {
    /// Install a version that was downloaded earlier. If there's one, this
    /// ends here and the new one opens instead, with `args`. It may do so in
    /// another directory.
    pub fn install_waiting(&self, args: Vec<OsString>) {
        // Velopack only takes text. Without it, this can wait for a restart.
        let args: Result<Vec<_>, _> = args.into_iter().map(OsString::into_string).collect();
        // On Windows, installing an update ends every copy that's open,
        // whatever it's in the middle of.
        let now = args.is_ok() && self.0.alone();
        VelopackApp::build()
            .set_args(args.unwrap_or_default())
            .set_auto_apply_on_startup(now)
            .run();
    }

    /// Where its updates come from. `args` are for opening it again.
    pub fn source(self, args: Vec<OsString>) -> Option<Arc<dyn Source>> {
        // Another folder or address, to rehearse a release.
        let place = std::env::var("SCROLLRACK_UPDATES").ok();
        let source: Box<dyn UpdateSource> = match place.filter(|p| !p.trim().is_empty()) {
            Some(place) => Box::new(AutoSource::new(&place)),
            None => Box::new(GitHub),
        };
        let manager = UpdateManager::new_boxed(source, None, None)
            .inspect_err(|e| eprintln!("updates: {e}"))
            .ok()?;
        Some(Arc::new(Velopack {
            manager,
            copies: self.0,
            args,
        }))
    }
}

/// The open copies of the app: each keeps a lock on the same file that others
/// can have as well.
struct Copies(Option<Locks>);

struct Locks {
    open: File,
    /// Had by the one that's looking for others, as it lets go of `open` for
    /// that. Nobody else may look then: they'd miss it.
    looking: File,
}

impl Copies {
    fn open(path: &Path) -> Self {
        let open = || {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let file = |path: &Path| {
                File::options()
                    .create(true)
                    .truncate(false)
                    .write(true)
                    .open(path)
            };
            let locks = Locks {
                open: file(path)?,
                looking: file(&path.with_extension("looking"))?,
            };
            locks.open.lock_shared()?;
            Ok(locks)
        };
        let locks: std::io::Result<Locks> = open();
        Copies(
            locks
                .inspect_err(|e| eprintln!("updates: can't lock {}: {e}", path.display()))
                .ok(),
        )
    }

    /// Whether this is the only one, as far as can be told.
    fn alone(&self) -> bool {
        let Some(Locks { open, looking }) = &self.0 else {
            return true;
        };
        // Both only for a moment, so that nobody waits for long.
        let _ = looking.lock();
        let _ = open.unlock();
        let alone = !matches!(open.try_lock(), Err(TryLockError::WouldBlock));
        let _ = open.unlock();
        let _ = open.lock_shared();
        let _ = looking.unlock();
        alone
    }
}

struct Velopack {
    manager: UpdateManager,
    copies: Copies,
    args: Vec<OsString>,
}

impl Source for Velopack {
    fn waiting(&self) -> Option<String> {
        Some(self.manager.get_update_pending_restart()?.Version)
    }

    fn fetch(&self, stage: &mut dyn FnMut(Stage)) -> Result<Option<String>, String> {
        // macOS runs an app that was opened where it was downloaded to from a
        // copy that can't be changed.
        let exe = std::env::current_exe().unwrap_or_default();
        if exe
            .components()
            .any(|c| c.as_os_str() == "AppTranslocation")
        {
            return Err(
                "macOS doesn't let Scroll Rack change where it is now. Quit it, move it to the \
                 Applications folder, and open it from there"
                    .to_string(),
            );
        }
        let found = self.manager.check_for_updates();
        let UpdateCheck::UpdateAvailable(update) = found.map_err(|e| e.to_string())? else {
            return Ok(self.waiting());
        };
        stage(Stage::Downloading(0));
        let (said, percents) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let (manager, update) = (&self.manager, &update);
            let download = scope.spawn(move || manager.download_updates(update, Some(said)));
            // Ends when the download does, which drops the other end.
            for percent in percents {
                stage(Stage::Downloading(percent.clamp(0, 100) as u8));
            }
            download.join()
        })
        .map_err(|_| "it stopped unexpectedly".to_string())?
        .map_err(|e| e.to_string())?;
        Ok(Some(update.TargetFullRelease.Version))
    }

    fn install(&self) -> Result<(), String> {
        let update = (self.manager.get_update_pending_restart())
            .ok_or("The update isn't there any more. Check for it again in the settings.")?;
        if !self.copies.alone() {
            return Err(
                "Scroll Rack is open more than once. Close the others, then restart this one."
                    .to_string(),
            );
        }
        (self.manager)
            .wait_exit_then_apply_updates(update, false, true, &self.args)
            .map_err(|e| format!("Couldn't install the update: {e}"))
    }
}

/// The releases on GitHub.
///
/// Velopack has a source for these too, but that asks GitHub's API, which only
/// answers 60 times an hour per address, and everyone behind the same VPN has
/// the same one. The files of a release can be had without it. They only have
/// to be known by name, see `tools/package.sh`.
struct GitHub;

impl GitHub {
    const RELEASES: &str = "https://github.com/alexrr20/scrollrack/releases";
    /// For a list, and for a whole download on a slow connection. Without
    /// these it would wait forever for an answer that doesn't come.
    const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);
    const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60 * 60);

    fn options(timeout: Duration) -> HttpOptions {
        HttpOptions {
            Headers: vec![HttpHeader {
                Name: "User-Agent".to_string(),
                Value: concat!("scrollrack/", env!("CARGO_PKG_VERSION")).to_string(),
            }],
            TimeoutMilliseconds: timeout.as_millis() as u64,
        }
    }
}

/// How many releases to go back at most. The whole package is downloaded in one
/// go if there are more.
const MAX_STEPS: usize = 10;

/// The packages that lead from the installed version to the latest one. `get`
/// reads a file of a release.
///
/// The list in each release has its own packages, one of them the small update
/// from the release before, and names that one.
fn feed(
    app: &Manifest,
    channel: &str,
    get: impl Fn(&str) -> Result<String, velopack::Error>,
) -> Result<VelopackAssetFeed, velopack::Error> {
    let read = |release: &str| -> Result<VelopackAssetFeed, velopack::Error> {
        let list = get(&format!("{release}/releases.{channel}.json"))?;
        Ok(serde_json::from_str(&list)?)
    };
    let mut feed = read("latest/download")?;
    let mut before = app.version.clone();
    for _ in 0..MAX_STEPS {
        let versions = feed.Assets.iter().map(|asset| asset.Version.parse());
        let Some(oldest) = versions.filter_map(Result::ok).min() else {
            return Ok(feed);
        };
        if oldest <= app.version {
            return Ok(feed);
        }
        if oldest == before {
            break;
        }
        let Ok(more) = read(&format!("download/v{oldest}")) else {
            break;
        };
        feed.Assets.extend(more.Assets);
        before = oldest;
    }
    // Small updates only work one after the other, from this version on.
    feed.Assets
        .retain(|asset| !asset.Type.eq_ignore_ascii_case("Delta"));
    Ok(feed)
}

impl UpdateSource for GitHub {
    fn get_release_feed(
        &self,
        channel: &str,
        app: &Manifest,
        _: &str,
    ) -> Result<VelopackAssetFeed, velopack::Error> {
        let options = Self::options(Self::ANSWER_TIMEOUT);
        feed(app, channel, |file| {
            download_url_as_string(&format!("{}/{file}", Self::RELEASES), Some(&options))
        })
    }

    fn download_release_entry(
        &self,
        asset: &VelopackAsset,
        to: &Path,
        progress: Option<std::sync::mpsc::Sender<i16>>,
    ) -> Result<(), velopack::Error> {
        let (version, file) = (&asset.Version, &asset.FileName);
        let url = format!("{}/download/v{version}/{file}", Self::RELEASES);
        let options = Self::options(Self::DOWNLOAD_TIMEOUT);
        download_url_to_file(&url, to, Some(&options), |percent| {
            if let Some(progress) = &progress {
                let _ = progress.send(percent);
            }
        })
    }
}

// ---------------------------------------------------------------------------
// When to update

pub struct Updates {
    source: Arc<dyn Source>,
    /// Whether the user wants this to happen on its own. `None` while that
    /// isn't known: it's in the user database.
    automatic: Option<bool>,
    /// The version that waits to be installed.
    ready: Option<SharedString>,
    /// While looking for an update.
    stage: Option<Stage>,
    /// How that went the last time.
    note: Option<SharedString>,
    failed: bool,
    /// The account server doesn't take this version any more.
    too_old: bool,
    /// When it was last looked for. The second clock stands still while the
    /// computer sleeps, but nobody sets it.
    last: Option<(SystemTime, Instant)>,
    work: Option<Task<()>>,
    installing: Option<Task<()>>,
    /// Until the next look at whether it's time.
    timer: Option<Task<()>>,
}

struct GlobalUpdates(Entity<Updates>);

impl Global for GlobalUpdates {}

/// Without this the app doesn't update itself.
pub fn init(source: Arc<dyn Source>, cx: &mut App) {
    let updates = cx.new(|cx| {
        cx.observe_global::<Preferences>(Updates::preferences_changed)
            .detach();
        // What's there and wasn't installed at the start.
        let waiting = source.clone();
        run(
            cx,
            move || waiting.waiting(),
            |this: &mut Updates, version, cx| {
                this.ready = this.ready.take().or(version.map(Into::into));
                cx.notify();
            },
        )
        .detach();
        Updates {
            source,
            automatic: None,
            ready: None,
            stage: None,
            note: None,
            failed: false,
            too_old: false,
            last: None,
            work: None,
            installing: None,
            timer: None,
        }
    });
    cx.set_global(GlobalUpdates(updates));
}

impl Updates {
    pub fn global(cx: &App) -> Option<Entity<Updates>> {
        cx.try_global::<GlobalUpdates>().map(|g| g.0.clone())
    }

    /// The version that only takes a restart.
    pub fn ready(&self) -> Option<&SharedString> {
        self.ready.as_ref()
    }

    /// How it's going, if there's something to say.
    pub fn status(&self) -> Option<SharedString> {
        match &self.ready {
            Some(version) => Some(
                format!(
                    "Version {version} is ready. It's installed when you restart or next open \
                     the app."
                )
                .into(),
            ),
            None => self.note.clone(),
        }
    }

    fn preferences_changed(&mut self, cx: &mut Context<Self>) {
        let automatic = cx.try_global::<Preferences>().map(|p| p.app_updates);
        if automatic == self.automatic {
            return;
        }
        let before = std::mem::replace(&mut self.automatic, automatic);
        match before {
            None => self.sleep(START_DELAY, cx),
            Some(_) => self.look(cx),
        }
    }

    fn sleep(&mut self, time: Duration, cx: &mut Context<Self>) {
        self.timer = (self.automatic == Some(true)).then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(time).await;
                let _ = this.update(cx, |this, cx| this.look(cx));
            })
        });
    }

    /// Check if it's time to.
    fn look(&mut self, cx: &mut Context<Self>) {
        if self.automatic == Some(true) && self.is_due(cx) {
            self.check(cx);
        }
        // Timers stand still while the computer sleeps, so no longer than this.
        self.sleep(SOON, cx);
    }

    fn is_due(&self, cx: &App) -> bool {
        let Some((date, clock)) = self.last else {
            return true;
        };
        let interval = match self.failed || (self.too_old && self.ready.is_none()) {
            true => SOON,
            false => INTERVAL,
        };
        let clock = cx.background_executor().now().duration_since(clock);
        clock.max(date.elapsed().unwrap_or_default()) >= interval
    }

    /// Look for a new version now, and download it.
    pub fn check(&mut self, cx: &mut Context<Self>) {
        if self.work.is_some() {
            return;
        }
        self.last = Some((SystemTime::now(), cx.background_executor().now()));
        self.stage = Some(Stage::Checking);
        self.note = None;
        self.failed = false;
        let (said, mut stages) = mpsc::unbounded();
        let source = self.source.clone();
        let work = cx.background_spawn(async move {
            guard(|| {
                source.fetch(&mut |stage| {
                    let _ = said.unbounded_send(stage);
                })
            })
            .map_err(|e| e.to_string())
        });
        self.work = Some(cx.spawn(async move |this, cx| {
            // Ends when the work does, which drops the other end.
            while let Some(stage) = stages.next().await {
                let _ = this.update(cx, |this, cx| {
                    this.stage = Some(stage);
                    cx.notify();
                });
            }
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                this.work = None;
                let stage = this.stage.take();
                match result {
                    Ok(Some(version)) => this.ready = Some(version.into()),
                    Ok(None) => this.note = Some("You have the latest version.".into()),
                    Err(e) => {
                        let what = match stage {
                            Some(Stage::Downloading(_)) => "download the update",
                            _ => "check for updates",
                        };
                        let note = format!("Couldn't {what}: {e}.");
                        eprintln!("updates: {note}");
                        this.note = Some(note.into());
                        this.failed = true;
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Quit, have the update installed, and open again.
    pub fn restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.installing.is_some() {
            return;
        }
        let source = self.source.clone();
        self.installing = Some(run_in(
            window,
            cx,
            move || {
                let result = guard(|| source.install()).map_err(|e| e.to_string());
                (result, source.waiting())
            },
            |this, (result, waiting), window, cx| match result {
                // Whatever isn't saved yet is on the way out, see
                // `on_app_quit`.
                Ok(()) => cx.quit(),
                Err(e) => {
                    this.installing = None;
                    this.ready = waiting.map(Into::into);
                    ui::notify_error(e, window, cx);
                    cx.notify();
                }
            },
        ));
    }
}

/// Note whether the account server still takes this version. If not, it's time
/// for a new one.
pub fn set_too_old(too_old: bool, cx: &mut App) {
    let Some(updates) = Updates::global(cx) else {
        return;
    };
    updates.update(cx, |this, cx| {
        let before = std::mem::replace(&mut this.too_old, too_old);
        if too_old && !before && this.automatic == Some(true) && this.ready.is_none() {
            this.check(cx);
        }
    });
}

// ---------------------------------------------------------------------------
// What to show

/// What the user can do about updates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Check,
    Restart,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Action::Check => "Check for updates",
            Action::Restart => "Restart to update",
        }
    }

    pub fn run(self, window: &mut Window, cx: &mut App) {
        let Some(updates) = Updates::global(cx) else {
            return;
        };
        updates.update(cx, |updates, cx| match self {
            Action::Check => updates.check(cx),
            Action::Restart => updates.restart(window, cx),
        });
    }
}

/// The button for what can be done now, or how far that is. `None` if this
/// copy doesn't update itself.
pub fn button(id: &'static str, cx: &App) -> Option<Button> {
    let updates = Updates::global(cx)?;
    let now = updates.read(cx);
    let button = ui::button(id).outline();
    let action = match (&now.ready, now.stage) {
        (Some(_), _) => Action::Restart,
        (None, None) => Action::Check,
        (None, Some(Stage::Checking)) => {
            return Some(button.label("Checking…").disabled(true));
        }
        (None, Some(Stage::Downloading(percent))) => {
            let label = format!("Downloading… {percent}%");
            return Some(button.label(label).disabled(true));
        }
    };
    Some(
        button
            .label(action.label())
            .disabled(now.installing.is_some())
            .on_click(move |_, window, cx| action.run(window, cx)),
    )
}

/// What to say when the account server doesn't take this version any more, and
/// what the user can do about it.
pub fn too_old(cx: &App) -> (SharedString, Option<Action>) {
    let problem = "This version of Scroll Rack is too old to sync.";
    let updates = Updates::global(cx);
    let (rest, action) = match updates.as_ref().map(|updates| updates.read(cx)) {
        None => ("Please update it.", None),
        Some(now) if now.ready.is_some() => {
            ("Restart it to get the new one.", Some(Action::Restart))
        }
        Some(now) if now.work.is_some() => ("The update is on its way.", None),
        Some(now) => match (&now.note, now.automatic) {
            (Some(note), _) if now.failed => (note.as_str(), Some(Action::Check)),
            (_, Some(true)) => ("The update is on its way.", None),
            _ => ("There should be a new one.", Some(Action::Check)),
        },
    };
    (format!("{problem} {rest}").into(), action)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_of_the_app_know_of_each_other() {
        let dir = std::env::temp_dir().join(format!("scrollrack-copies-{}", std::process::id()));
        let path = dir.join("data").join("app-lock");
        let first = Copies::open(&path);
        assert!(first.alone());
        let second = Copies::open(&path);
        assert!(!first.alone());
        assert!(!second.alone());
        drop(first);
        assert!(second.alone());
        assert!(second.alone(), "still has its lock, which isn't in its way");
        std::fs::remove_dir_all(&dir).unwrap();
        // Better than never updating.
        assert!(Copies(None).alone());
    }

    #[test]
    fn copies_that_look_at_the_same_time_see_each_other() {
        let dir = std::env::temp_dir().join(format!("scrollrack-looking-{}", std::process::id()));
        let copies: Vec<_> = (0..4)
            .map(|_| Copies::open(&dir.join("app-lock")))
            .collect();
        std::thread::scope(|scope| {
            for copy in &copies {
                scope.spawn(|| {
                    for _ in 0..2000 {
                        assert!(!copy.alone());
                    }
                });
            }
        });
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// What `tools/package.sh` puts in the list of a release.
    fn list(version: &str, before: Option<&str>) -> String {
        let asset = |version: &str, kind: &str| {
            format!(
                r#"{{"Version": "{version}", "Type": "{kind}", "FileName": "{version}-{kind}"}}"#
            )
        };
        let mut assets = vec![asset(version, "Full")];
        if let Some(before) = before {
            assets.extend([asset(version, "Delta"), asset(before, "Full")]);
        }
        format!(r#"{{"Assets": [{}]}}"#, assets.join(","))
    }

    /// The files that can be downloaded with `installed`, and the lists that
    /// were read to find out.
    fn found(
        installed: &str,
        lists: &[(&str, String)],
    ) -> (Result<Vec<String>, String>, Vec<String>) {
        let app = Manifest {
            version: installed.parse().unwrap(),
            ..Manifest::default()
        };
        let read = std::cell::RefCell::new(Vec::new());
        let feed = feed(&app, "osx", |file| {
            let release = file.strip_suffix("/releases.osx.json").unwrap();
            read.borrow_mut().push(release.to_string());
            (lists.iter())
                .find(|(name, _)| *name == release)
                .map(|(_, list)| list.clone())
                .ok_or(velopack::Error::Other("404".to_string()))
        });
        let files = feed.map_err(|e| e.to_string()).map(|feed| {
            let mut files: Vec<_> = feed.Assets.into_iter().map(|a| a.FileName).collect();
            files.sort();
            files.dedup();
            files
        });
        (files, read.into_inner())
    }

    #[test]
    fn small_updates_are_found_back_to_the_installed_version() {
        let lists = [
            ("latest/download", list("0.1.10", Some("0.1.9"))),
            ("download/v0.1.9", list("0.1.9", Some("0.1.2"))),
            ("download/v0.1.2", list("0.1.2", Some("0.1.0"))),
        ];
        let latest = ["0.1.10-Delta", "0.1.10-Full", "0.1.9-Full"];
        // Up to date, or one version behind: that takes one list.
        for installed in ["0.1.10", "0.1.9", "0.2.0"] {
            let (files, read) = found(installed, &lists);
            assert_eq!(files.unwrap(), latest, "{installed}");
            assert_eq!(read, ["latest/download"], "{installed}");
        }
        let (files, read) = found("0.1.0", &lists);
        assert_eq!(
            files.unwrap(),
            [
                "0.1.0-Full",
                "0.1.10-Delta",
                "0.1.10-Full",
                "0.1.2-Delta",
                "0.1.2-Full",
                "0.1.9-Delta",
                "0.1.9-Full"
            ]
        );
        assert_eq!(
            read,
            ["latest/download", "download/v0.1.9", "download/v0.1.2"]
        );
    }

    #[test]
    fn a_gap_between_the_releases_takes_a_whole_download() {
        // 0.1.2 was deleted.
        let lists = [
            ("latest/download", list("0.1.4", Some("0.1.3"))),
            ("download/v0.1.3", list("0.1.3", Some("0.1.2"))),
        ];
        let (files, _) = found("0.1.0", &lists);
        assert_eq!(files.unwrap(), ["0.1.2-Full", "0.1.3-Full", "0.1.4-Full"]);
        // The first release there names none before it.
        let first = [
            ("latest/download", list("0.1.4", None)),
            ("download/v0.1.4", list("0.1.4", None)),
        ];
        let (files, read) = found("0.1.0", &first);
        assert_eq!(files.unwrap(), ["0.1.4-Full"]);
        assert_eq!(read, ["latest/download", "download/v0.1.4"]);
        assert_eq!(found("0.1.0", &[]).0.unwrap_err(), "404");
        let empty = [("latest/download", r#"{"Assets": []}"#.to_string())];
        assert!(found("0.1.0", &empty).0.unwrap().is_empty());
    }
}
