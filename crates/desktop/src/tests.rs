//! The whole app in a headless window, against a server in memory: signing
//! in, syncing in the background, and what remote changes do to the views.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Context, Entity, SharedString, TestAppContext,
    VisualTestContext, Window, px, size,
};
use mooligan_core::collection::{self, Slot};
use mooligan_core::decks::{self, DeckUpdate};
use mooligan_core::model::Board;
use mooligan_core::sync::account::{self, CollectionChoice};
use mooligan_core::sync::protocol::{
    Account, Device, ErrorBody, ErrorCode, Export, SyncRequest, SyncResponse, VerifyResponse,
};
use mooligan_core::sync::testkit::{self, MemoryServer, card_id};
use mooligan_core::sync::{self as core_sync, ApiError, Db as _, TokenStore, Transport};
use rusqlite::Connection;

use crate::app::{self, MooliganApp, Startup, Tab};
use crate::catalog::Catalog;
use crate::deck_editor::DeckEditor;
use crate::image_cache;
use crate::sync::{Config, Server};
use crate::user_data::{self, UserData};

const URL: &str = "https://test.invalid";
const EMAIL: &str = "me@example.com";
const CODE: &str = "123456";

// ---------------------------------------------------------------------------
// The server

#[derive(Default)]
struct Fake {
    memory: MemoryServer,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// Every request, in order.
    log: Vec<String>,
    offline: bool,
    /// Answer syncs with this.
    refuse: Option<ErrorCode>,
    /// Answer this many syncs, then refuse the rest with the code.
    refuse_after: Option<(u32, ErrorCode)>,
    /// Runs once, during the next sync: another program doing something.
    during: Option<Box<dyn FnOnce() + Send>>,
    /// The token of every sync, in order.
    sync_tokens: Vec<String>,
    /// Copies the account says it has.
    copies: u64,
    devices: Vec<Device>,
    tokens: u32,
}

impl Fake {
    fn request(&self, what: impl Into<String>) -> Result<(), ApiError> {
        let mut state = self.state.lock().unwrap();
        state.log.push(what.into());
        if state.offline {
            return Err(ApiError::Offline("no network".into()));
        }
        Ok(())
    }

    /// The requests since the last call.
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.state.lock().unwrap().log)
    }

    fn set(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.state.lock().unwrap());
    }
}

fn refused(code: ErrorCode) -> ApiError {
    ApiError::Server(ErrorBody {
        code,
        // What the real server says; the app shows it.
        message: match code {
            ErrorCode::AccountFull => "the account is full: too many decks".into(),
            _ => String::new(),
        },
    })
}

struct Connected {
    fake: Arc<Fake>,
    token: Option<String>,
}

impl Transport for Connected {
    fn sync(&self, request: &SyncRequest) -> Result<SyncResponse, ApiError> {
        self.fake.request("sync")?;
        let token = self.token.clone().expect("a token");
        let (refuse, during) = {
            let mut state = self.fake.state.lock().unwrap();
            state.sync_tokens.push(token);
            let after = match &mut state.refuse_after {
                Some((0, code)) => Some(*code),
                Some((n, _)) => {
                    *n -= 1;
                    None
                }
                None => None,
            };
            (after.or(state.refuse), state.during.take())
        };
        let response = match refuse {
            Some(code) => Err(refused(code)),
            None => self.fake.memory.sync(request),
        };
        if let Some(during) = during {
            during();
        }
        response
    }
}

impl Server for Connected {
    fn request_code(&self, email: &str) -> Result<(), ApiError> {
        self.fake.request(format!("code {email}"))
    }

    fn verify_code(&self, email: &str, code: &str) -> Result<VerifyResponse, ApiError> {
        self.fake.request(format!("verify {email} {code}"))?;
        if code != CODE {
            return Err(refused(ErrorCode::InvalidCode));
        }
        let mut state = self.fake.state.lock().unwrap();
        state.tokens += 1;
        Ok(VerifyResponse {
            token: format!("token-{}", state.tokens),
            account: Account {
                email: email.into(),
                collection_copies: state.copies,
                ..the_account()
            },
        })
    }

    fn devices(&self) -> Result<Vec<Device>, ApiError> {
        self.fake.request("devices")?;
        Ok(self.fake.state.lock().unwrap().devices.clone())
    }

    fn remove_device(&self, id: &str) -> Result<(), ApiError> {
        self.fake.request(format!("remove {id}"))
    }

    fn logout(&self) -> Result<(), ApiError> {
        let token = self.token.as_deref().unwrap();
        self.fake.request(format!("logout {token}"))
    }

    fn delete_account(&self) -> Result<(), ApiError> {
        let token = self.token.as_deref().unwrap();
        self.fake.request(format!("delete {token}"))
    }

    fn export(&self) -> Result<Export, ApiError> {
        self.fake.request("export")?;
        Ok(Export {
            account: the_account(),
            created_at: 0,
            devices: self.fake.state.lock().unwrap().devices.clone(),
            decks: Vec::new(),
            deck_cards: Vec::new(),
            collection: Vec::new(),
        })
    }
}

fn the_account() -> Account {
    Account {
        id: "11111111-1111-4111-8111-111111111111".into(),
        email: EMAIL.into(),
        decks: 0,
        collection_copies: 0,
    }
}

/// Another account, that another program signs the database into.
fn account_b() -> Account {
    Account {
        id: "22222222-2222-4222-8222-222222222222".into(),
        email: "b@example.com".into(),
        decks: 0,
        collection_copies: 0,
    }
}

/// What `mooligan account login` with another account does.
fn sign_into_b(user: &UserData, dir: &Path) {
    TokenStore::Files(dir.to_path_buf())
        .save("key-b", "token-b")
        .unwrap();
    user.with(|c| account::link(c, &account_b(), URL, "key-b", CollectionChoice::Combine).unwrap());
}

/// Another computer on the same account.
struct Other {
    conn: Connection,
    fake: Arc<Fake>,
}

impl Other {
    fn new(fake: &Arc<Fake>) -> Self {
        let conn = testkit::device();
        testkit::link_device(&conn, &the_account());
        let other = Other {
            conn,
            fake: fake.clone(),
        };
        other.sync();
        other
    }

    fn sync(&self) {
        core_sync::sync(&self.conn, &self.fake.memory).unwrap();
    }

    fn edit<R>(&self, edit: impl FnOnce(&Connection) -> R) -> R {
        let result = edit(&self.conn);
        self.sync();
        result
    }
}

// ---------------------------------------------------------------------------
// The app

struct Ui<'a> {
    cx: &'a mut TestAppContext,
    window: AnyWindowHandle,
    app: Entity<MooliganApp>,
    user: UserData,
    fake: Arc<Fake>,
    dir: PathBuf,
}

impl Drop for Ui<'_> {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[derive(Default)]
struct Setup {
    no_server: bool,
    signed_in: bool,
    /// Runs on the database before the app opens it.
    data: Option<fn(&Connection)>,
}

fn open(cx: &mut TestAppContext, setup: Setup) -> Ui<'_> {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "mooligan-desktop-{}-{}",
        std::process::id(),
        COUNT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let tokens = TokenStore::Files(dir.clone());
    let fake = Arc::new(Fake::default());

    let conn = testkit::device();
    if setup.signed_in {
        testkit::link_device(&conn, &the_account());
        tokens.save("key", "token-0").unwrap();
    }
    if let Some(data) = setup.data {
        data(&conn);
    }
    let user = UserData::from_connection(conn);
    let config = Config {
        server: (!setup.no_server).then(|| URL.to_string()),
        tokens,
        connect: Arc::new({
            let fake = fake.clone();
            move |url, token| {
                assert_eq!(url, URL);
                Ok(Arc::new(Connected {
                    fake: fake.clone(),
                    token: token.map(str::to_string),
                }))
            }
        }),
    };
    let catalog = Catalog::from_connection(testkit::device());
    cx.update(|cx| {
        gpui_kit::init(cx);
        image_cache::init(cx);
        user_data::init(cx);
        // Dialogs close at once.
        cx.set_reduce_motion(true);
    });
    let opening = cx.update(|cx| {
        let user = user.clone();
        gpui_kit::open_window(app::window_options(), cx, move |window, cx| {
            let startup = Startup {
                tab: Some(Tab::Decks),
                ..Startup::default()
            };
            cx.new(|cx| {
                MooliganApp::new(Ok(catalog), Some(Ok((user, config))), startup, window, cx)
            })
        })
    });
    cx.run_until_parked();
    let (window, app) = futures::FutureExt::now_or_never(opening).unwrap().unwrap();
    // As with a screen reader running: two elements with the same identity
    // panic then.
    VisualTestContext::from_window(window, cx).simulate_accessibility_activation();
    let mut ui = Ui {
        cx,
        window,
        app,
        user,
        fake,
        dir,
    };
    ui.frame();
    ui
}

impl Ui<'_> {
    /// Let everything that's ready run, and draw.
    fn frame(&mut self) {
        for _ in 0..3 {
            self.cx.run_until_parked();
            self.window
                .update(self.cx, |_, window, cx| window.render_frame(cx))
                .unwrap();
        }
    }

    fn wait(&mut self, seconds: f32) {
        self.cx
            .executor()
            .advance_clock(Duration::from_secs_f32(seconds));
        self.frame();
    }

    fn has(&mut self, id: &str) -> bool {
        let id = SharedString::from(id.to_string());
        self.window
            .update(self.cx, |_, window, _| window.try_find(id).is_some())
            .unwrap()
    }

    fn click(&mut self, id: &str) {
        let id = SharedString::from(id.to_string());
        self.window
            .update(self.cx, |_, window, cx| window.click(id, cx))
            .unwrap();
        self.frame();
    }

    fn input(&mut self, text: &str) {
        self.window
            .update(self.cx, |_, window, cx| window.input(text, cx))
            .unwrap();
        self.frame();
    }

    fn press(&mut self, key: &str) {
        self.window
            .update(self.cx, |_, window, cx| window.press(key, cx))
            .unwrap();
        self.frame();
    }

    /// Everything written in the window.
    fn text(&mut self) -> String {
        self.frame();
        self.window
            .update(self.cx, |_, window, _| {
                gpui_kit::base::test_support::texts(window)
                    .iter()
                    .map(|t| t.text().to_string())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap()
    }

    #[track_caller]
    fn sees(&mut self, what: &str) {
        let text = self.text();
        assert!(text.contains(what), "no {what:?} in:\n{text}");
    }

    #[track_caller]
    fn sees_no(&mut self, what: &str) {
        let text = self.text();
        assert!(!text.contains(what), "{what:?} in:\n{text}");
    }

    fn db<R>(&self, f: impl FnOnce(&Connection) -> R) -> R {
        self.user.with(f)
    }

    fn copies(&self) -> i64 {
        self.db(|c| testkit::collection_of(c).values().sum())
    }

    fn signed_in(&self) -> bool {
        self.db(|c| account::current(c).unwrap().is_some())
    }

    /// Edit as the views do.
    fn edit(&mut self, edit: impl FnOnce(&Connection)) {
        self.db(edit);
        self.cx.update(|cx| {
            user_data::Revision::decks_changed(cx);
            user_data::Revision::collection_changed(cx);
        });
    }

    fn leave_and_come_back(&mut self) {
        VisualTestContext::from_window(self.window, self.cx).deactivate_window();
        self.window
            .update(self.cx, |_, window, _| window.activate_window())
            .unwrap();
        self.frame();
    }

    fn resize(&mut self, width: f32, height: f32) {
        VisualTestContext::from_window(self.window, self.cx)
            .simulate_resize(size(px(width), px(height)));
        self.wait(1.);
    }

    fn open_deck(&mut self, id: &str) {
        let (app, id) = (self.app.clone(), id.to_string());
        self.window
            .update(self.cx, |_, window, cx| {
                app.update(cx, |app, cx| app.open_deck(id, window, cx))
            })
            .unwrap();
        self.frame();
    }

    /// The decks listed in the Decks tab.
    fn decks(&mut self) -> Vec<String> {
        self.frame();
        let app = self.app.clone();
        self.cx.update(|cx| app.read(cx).decks().read(cx).names())
    }

    /// The open deck's name and number of cards, unless it's gone.
    fn deck(&mut self) -> Option<(String, u32)> {
        self.frame();
        let app = self.app.clone();
        self.cx
            .update(|cx| app.read(cx).editor().unwrap().read(cx).shown())
    }

    fn in_editor(
        &mut self,
        f: impl FnOnce(&mut DeckEditor, &mut Window, &mut Context<DeckEditor>),
    ) {
        let app = self.app.clone();
        self.window
            .update(self.cx, |_, window, cx| {
                let editor = app.read(cx).editor().unwrap();
                editor.update(cx, |editor, cx| f(editor, window, cx));
            })
            .unwrap();
        self.frame();
    }

    /// From the button to the code having been accepted.
    fn enter_code(&mut self) {
        self.click("account");
        self.input(EMAIL);
        self.click("account-send-code");
        self.sees("Enter the 6-digit code we sent to me@example.com.");
        self.input(CODE);
        self.press("enter");
    }
}

fn add_cards(conn: &Connection, n: i32) {
    collection::add(conn, &Slot::new(card_id(0)), n).unwrap();
}

fn two_cards(conn: &Connection) {
    add_cards(conn, 2);
}

// ---------------------------------------------------------------------------
// Syncing in the background

#[gpui_kit::test]
fn signed_out_asks_nothing(cx: &mut TestAppContext) {
    let mut ui = open(cx, Setup::default());
    assert!(ui.has("account"));
    ui.edit(two_cards);
    ui.wait(10.);
    ui.leave_and_come_back();
    ui.wait(1000.);
    ui.click("account");
    ui.sees("works without an account");
    ui.wait(100.);
    assert_eq!(ui.fake.take(), [""; 0]);
}

#[gpui_kit::test]
fn no_server_no_button(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            no_server: true,
            ..Setup::default()
        },
    );
    assert!(!ui.has("account"));
    ui.wait(100.);
    assert_eq!(ui.fake.take(), [""; 0]);
}

#[gpui_kit::test]
fn the_saved_server_is_enough_when_signed_in(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            no_server: true,
            signed_in: true,
            ..Setup::default()
        },
    );
    assert!(ui.has("account"));
    assert_eq!(ui.fake.take(), ["sync"]);
}

fn signed_in(cx: &mut TestAppContext) -> Ui<'_> {
    let mut ui = open(
        cx,
        Setup {
            signed_in: true,
            ..Setup::default()
        },
    );
    assert_eq!(ui.fake.take(), ["sync"], "one sync at the start");
    ui.wait(10.);
    assert_eq!(ui.fake.take(), [""; 0]);
    ui
}

#[gpui_kit::test]
fn edits_sync_once_when_they_stop(cx: &mut TestAppContext) {
    let mut ui = signed_in(cx);
    for _ in 0..5 {
        ui.edit(two_cards);
        ui.wait(1.);
    }
    assert_eq!(ui.fake.take(), [""; 0]);
    ui.wait(3.);
    assert_eq!(ui.fake.take(), ["sync"]);
    ui.wait(20.);
    assert_eq!(ui.fake.take(), [""; 0]);
    assert_eq!(testkit::collection_of(&Other::new(&ui.fake).conn).len(), 1);
}

#[gpui_kit::test]
fn remote_changes_show_up_without_a_loop(cx: &mut TestAppContext) {
    let mut ui = signed_in(cx);
    let other = Other::new(&ui.fake);
    other.edit(|c| decks::create_deck(c, "From afar", None).unwrap());
    other.edit(two_cards);
    assert_eq!(ui.decks(), [""; 0]);
    ui.wait(51.);
    assert_eq!(ui.decks(), ["From afar"]);
    assert_eq!(ui.copies(), 2);
    assert_eq!(ui.fake.take(), ["sync"]);
    ui.wait(30.);
    assert_eq!(ui.fake.take(), [""; 0], "applying isn't an edit");
    ui.wait(31.);
    assert_eq!(ui.fake.take(), ["sync"], "every minute");
}

#[gpui_kit::test]
fn focus_syncs(cx: &mut TestAppContext) {
    let mut ui = signed_in(cx);
    ui.leave_and_come_back();
    assert_eq!(ui.fake.take(), ["sync"]);
    ui.leave_and_come_back();
    assert_eq!(ui.fake.take(), [""; 0], "not twice in a row");
}

#[gpui_kit::test]
fn one_more_after_a_running_sync(cx: &mut TestAppContext) {
    let mut ui = signed_in(cx);
    let app = ui.app.clone();
    ui.cx.update(|cx| {
        let account = app.read(cx).account();
        account.update(cx, |account, cx| {
            account.sync_now(cx);
            assert!(account.syncing().is_some());
            for _ in 0..3 {
                account.sync_now(cx);
            }
        });
    });
    ui.frame();
    assert_eq!(ui.fake.take(), ["sync", "sync"]);
    ui.wait(30.);
    assert_eq!(ui.fake.take(), [""; 0]);
}

#[gpui_kit::test]
fn offline_backs_off_and_recovers(cx: &mut TestAppContext) {
    let mut ui = signed_in(cx);
    ui.fake.set(|s| s.offline = true);
    // 60 s after the last, then 60, 120, 240, 480, 600, 600 seconds apart.
    for wait in [50., 60., 120., 240., 480., 600., 600.] {
        ui.wait(wait - 1.);
        assert_eq!(ui.fake.take(), [""; 0], "before {wait} s");
        ui.wait(1.);
        assert_eq!(ui.fake.take(), ["sync"], "after {wait} s");
    }
    // Edits still try, but not all the time.
    for _ in 0..4 {
        ui.edit(two_cards);
        ui.wait(4.);
    }
    assert_eq!(ui.fake.take(), ["sync"]);
    // Nothing pops up; the dialog says it.
    ui.click("account");
    ui.sees("Offline, will retry. Last synced");
    ui.fake.take();
    ui.fake.set(|s| s.offline = false);
    ui.click("account-sync");
    assert_eq!(ui.fake.take(), ["sync"]);
    ui.sees("Last synced just now");
    ui.sees_no("Offline");
    ui.wait(61.);
    assert_eq!(ui.fake.take(), ["sync"], "back to every minute");
    assert_eq!(testkit::collection_of(&Other::new(&ui.fake).conn).len(), 1);
}

#[gpui_kit::test]
fn unauthorized_signs_out_quietly(cx: &mut TestAppContext) {
    let mut ui = signed_in(cx);
    ui.edit(two_cards);
    ui.fake.set(|s| s.refuse = Some(ErrorCode::Unauthorized));
    ui.wait(4.);
    assert_eq!(ui.fake.take(), ["sync"]);
    assert!(!ui.signed_in());
    assert!(!ui.dir.join("token-key").exists());
    assert_eq!(ui.copies(), 2);
    assert!(!ui.has("account-send-code"), "no dialog by itself");
    ui.edit(two_cards);
    ui.leave_and_come_back();
    ui.wait(2000.);
    assert_eq!(ui.fake.take(), [""; 0]);
    ui.click("account");
    ui.sees("This device was signed out of your account.");
    // The address is already there.
    ui.click("account-send-code");
    assert_eq!(ui.fake.take(), [format!("code {EMAIL}")]);
}

#[gpui_kit::test]
fn signing_into_another_account_meanwhile_stops_the_sync(cx: &mut TestAppContext) {
    let mut ui = signed_in(cx);
    ui.edit(two_cards);
    let (user, dir) = (ui.user.clone(), ui.dir.clone());
    ui.fake.set(|s| {
        s.sync_tokens.clear();
        s.during = Some(Box::new(move || sign_into_b(&user, &dir)));
    });
    ui.wait(4.);
    // Nothing more with a's token once the database is b's; then it carries
    // on as b.
    let tokens = std::mem::take(&mut ui.fake.state.lock().unwrap().sync_tokens);
    assert_eq!(tokens[0], "token-0");
    assert!(tokens.len() > 1, "{tokens:?}");
    assert!(tokens[1..].iter().all(|t| t == "token-b"), "{tokens:?}");
    let app = ui.app.clone();
    let link = ui
        .cx
        .update(|cx| app.read(cx).account().read(cx).link().cloned());
    assert_eq!(link.unwrap().account_id, account_b().id);
}

#[gpui_kit::test]
fn a_first_sync_cut_short_still_shows_what_came_in(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            data: Some(two_cards),
            ..Setup::default()
        },
    );
    Other::new(&ui.fake).edit(|c| decks::create_deck(c, "From afar", None).unwrap());
    // `mooligan account login`, then the first sync merges the account's
    // decks but sending is refused: the device was signed out meanwhile.
    TokenStore::Files(ui.dir.clone())
        .save("key", "token-0")
        .unwrap();
    ui.db(|c| testkit::link_device(c, &the_account()));
    ui.fake
        .set(|s| s.refuse_after = Some((1, ErrorCode::Unauthorized)));
    ui.leave_and_come_back();
    assert_eq!(ui.fake.take(), ["sync", "sync"]);
    assert!(!ui.signed_in());
    assert_eq!(ui.decks(), ["From afar"]);
}

#[gpui_kit::test]
fn a_failed_sign_out_keeps_syncing(cx: &mut TestAppContext) {
    let mut ui = signed_in(cx);
    // Signing out can't write to the database, so it stays signed in.
    ui.db(|c| c.execute_batch("PRAGMA query_only = 1").unwrap());
    ui.click("account");
    ui.click("account-sign-out");
    ui.wait(1.);
    assert!(ui.signed_in());
    ui.fake.take();
    ui.db(|c| c.execute_batch("PRAGMA query_only = 0").unwrap());
    // And syncing goes on as before.
    ui.wait(61.);
    assert_eq!(ui.fake.take(), ["sync"]);
}

#[gpui_kit::test]
fn a_full_account_keeps_trying(cx: &mut TestAppContext) {
    let mut ui = signed_in(cx);
    ui.fake.set(|s| s.refuse = Some(ErrorCode::AccountFull));
    ui.edit(two_cards);
    ui.wait(4.);
    assert_eq!(ui.fake.take(), ["sync"]);
    assert!(ui.signed_in());
    ui.click("account");
    ui.sees("The account is full: too many decks; these changes weren't synced. Will retry.");
    ui.fake.take();
    // Backing off as with any other failure: a minute after the first try,
    // then two.
    ui.wait(58.);
    assert_eq!(ui.fake.take(), [""; 0]);
    ui.wait(1.);
    assert_eq!(ui.fake.take(), ["sync"]);
    ui.wait(119.);
    assert_eq!(ui.fake.take(), [""; 0]);
    ui.wait(1.);
    assert_eq!(ui.fake.take(), ["sync"]);
    assert!(ui.signed_in());
    assert_eq!(ui.copies(), 2);
}

#[gpui_kit::test]
fn outdated_stops_until_asked(cx: &mut TestAppContext) {
    let mut ui = signed_in(cx);
    ui.fake.set(|s| s.refuse = Some(ErrorCode::UpdateRequired));
    ui.wait(51.);
    assert_eq!(ui.fake.take(), ["sync"]);
    ui.edit(two_cards);
    ui.wait(5.);
    ui.leave_and_come_back();
    ui.wait(2000.);
    assert_eq!(ui.fake.take(), [""; 0]);
    ui.click("account");
    ui.sees("too old to sync; please update");
    ui.fake.take();
    ui.click("account-sync");
    assert_eq!(ui.fake.take(), ["sync"]);
    assert!(ui.signed_in());
}

// ---------------------------------------------------------------------------
// The dialog

#[gpui_kit::test]
fn signing_in(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            data: Some(two_cards),
            ..Setup::default()
        },
    );
    let other = Other::new(&ui.fake);
    other.edit(|c| decks::create_deck(c, "From afar", None).unwrap());
    ui.click("account");
    ui.click("account-send-code");
    assert_eq!(ui.fake.take(), [""; 0], "no address yet");
    ui.input("  me@example.com ");
    ui.press("enter");
    ui.press("enter");
    assert_eq!(ui.fake.take(), ["code me@example.com"], "once");
    ui.sees("Enter the 6-digit code we sent to me@example.com.");

    ui.input("12");
    ui.press("enter");
    ui.sees("The code has 6 digits");
    ui.input("3999");
    ui.press("enter");
    assert_eq!(ui.fake.take(), ["verify me@example.com 123999"]);
    ui.sees("That code is wrong or has expired");
    ui.click("account-resend");
    assert_eq!(ui.fake.take(), ["code me@example.com"]);
    ui.sees("Another code is on its way.");

    ui.press("cmd-a");
    ui.input("123 456");
    ui.click("account-verify");
    // The first sync only asks, the second sends; then it's over.
    let log = ui.fake.take();
    assert_eq!(log[0], "verify me@example.com 123456");
    assert_eq!(log.iter().filter(|r| *r == "devices").count(), 1);
    assert!(log[1..].iter().all(|r| r == "devices" || r == "sync"));
    assert!(ui.signed_in());
    ui.sees(EMAIL);
    ui.sees("Last synced just now");
    assert_eq!(ui.decks(), ["From afar"]);
    other.sync();
    assert_eq!(testkit::collection_of(&other.conn).values().sum::<i64>(), 2);

    // Signing out keeps everything, and the server forgets the token.
    ui.click("account-sign-out");
    assert_eq!(ui.fake.take(), ["logout token-1"]);
    assert!(!ui.signed_in());
    assert_eq!(ui.copies(), 2);
    ui.sees("works without an account");
    ui.edit(two_cards);
    ui.wait(500.);
    assert_eq!(ui.fake.take(), [""; 0]);
}

/// Two cards here, three in the account, and the choice is up.
fn conflict(cx: &mut TestAppContext) -> Ui<'_> {
    let mut ui = open(
        cx,
        Setup {
            data: Some(two_cards),
            ..Setup::default()
        },
    );
    Other::new(&ui.fake).edit(|c| add_cards(c, 3));
    ui.fake.set(|s| s.copies = 3);
    ui.enter_code();
    ui.sees("2 cards here, 3 cards in the account");
    ui.sees("every card ends up doubled");
    ui.sees("backed up first");
    ui.fake.take();
    // Nothing is chosen yet.
    ui.click("account-choose");
    assert!(!ui.signed_in());
    ui
}

#[gpui_kit::test]
fn signing_in_combining(cx: &mut TestAppContext) {
    let mut ui = conflict(cx);
    ui.click("account-combine");
    ui.click("account-choose");
    assert!(ui.signed_in());
    assert_eq!(ui.copies(), 5);
    ui.sees("Last synced just now");
    assert!(!ui.fake.take().iter().any(|r| r.starts_with("logout")));
}

#[gpui_kit::test]
fn signing_in_using_the_accounts(cx: &mut TestAppContext) {
    let mut ui = conflict(cx);
    ui.click("account-combine");
    ui.click("account-use-account");
    ui.click("account-choose");
    assert!(ui.signed_in());
    assert_eq!(ui.copies(), 3);
    let other = Other::new(&ui.fake);
    assert_eq!(testkit::collection_of(&other.conn).values().sum::<i64>(), 3);
}

#[gpui_kit::test]
fn cancelling_gives_the_token_back(cx: &mut TestAppContext) {
    for how in ["account-cancel", "escape"] {
        let mut ui = conflict(cx);
        if how == "escape" {
            ui.press("escape");
        } else {
            ui.click(how);
        }
        ui.wait(1.);
        assert!(!ui.has("account-choose"), "{how}");
        assert_eq!(ui.fake.take(), ["logout token-1"], "{how}");
        assert!(!ui.signed_in());
        assert_eq!(ui.copies(), 2);
        ui.wait(500.);
        assert_eq!(ui.fake.take(), [""; 0]);
    }
}

#[gpui_kit::test]
fn a_late_token_is_given_back(cx: &mut TestAppContext) {
    let mut ui = open(cx, Setup::default());
    ui.click("account");
    ui.input(EMAIL);
    ui.click("account-send-code");
    ui.input(CODE);
    ui.fake.take();
    // Close it when the server has answered, but the dialog hasn't heard yet.
    ui.window
        .update(ui.cx, |_, window, cx| window.press("enter", cx))
        .unwrap();
    while ui.fake.state.lock().unwrap().tokens == 0 {
        assert!(ui.cx.executor().tick(), "it asks the server");
    }
    ui.window
        .update(ui.cx, |_, window, cx| window.press("escape", cx))
        .unwrap();
    ui.wait(1.);
    assert_eq!(
        ui.fake.take(),
        ["verify me@example.com 123456", "logout token-1"]
    );
    assert!(!ui.signed_in());
}

#[gpui_kit::test]
fn offline_while_signing_in(cx: &mut TestAppContext) {
    let mut ui = open(cx, Setup::default());
    ui.fake.set(|s| s.offline = true);
    ui.click("account");
    ui.input(EMAIL);
    ui.press("enter");
    ui.sees("Can't reach the server");
    ui.fake.set(|s| s.offline = false);
    ui.press("enter");
    ui.sees("Enter the 6-digit code");
    ui.click("account-change-email");
    ui.sees("works without an account");
}

#[gpui_kit::test]
fn devices_can_be_signed_out(cx: &mut TestAppContext) {
    let mut ui = signed_in(cx);
    let device = |id: &str, name: &str, current| Device {
        id: id.into(),
        name: name.into(),
        created_at: 0,
        last_used_at: 0,
        current,
    };
    ui.fake
        .set(|s| s.devices = vec![device("a", "Desk", true), device("b", "Laptop", false)]);
    ui.click("account");
    ui.sees("This device");
    ui.sees("Laptop");
    assert!(!ui.has("device-a"));
    ui.click("device-b");
    assert_eq!(ui.fake.take(), ["devices"], "it asks first");
    ui.click("ok");
    ui.wait(1.);
    assert_eq!(ui.fake.take(), ["remove b"]);
    ui.sees_no("Laptop");
    ui.sees("Desk");
}

// ---------------------------------------------------------------------------
// Remote changes and what the user is doing

/// A deck on both sides with a card in it, open here.
fn with_deck(cx: &mut TestAppContext) -> (Ui<'_>, Other, String) {
    let mut ui = signed_in(cx);
    let other = Other::new(&ui.fake);
    let deck = other.edit(|c| {
        let deck = decks::create_deck(c, "Burn", None).unwrap();
        decks::add_card(c, &deck.id, Board::Main, &card_id(0), 2).unwrap();
        deck.id
    });
    ui.wait(51.);
    ui.open_deck(&deck);
    assert_eq!(ui.deck(), Some(("Burn".into(), 2)));
    ui.fake.take();
    (ui, other, deck)
}

fn rename(conn: &Connection, deck: &str, name: &str) {
    let update = DeckUpdate {
        name: Some(name.into()),
        ..DeckUpdate::default()
    };
    decks::update_deck(conn, deck, &update).unwrap();
}

#[gpui_kit::test]
fn typing_survives_a_remote_change(cx: &mut TestAppContext) {
    let (mut ui, other, deck) = with_deck(cx);

    // In the editor's search box.
    ui.in_editor(|e, window, cx| e.search_box().update(cx, |i, cx| i.focus(window, cx)));
    ui.input("Card");
    other.edit(|c| decks::add_card(c, &deck, Board::Main, &card_id(2), 1).unwrap());
    ui.wait(62.);
    assert_eq!(ui.deck(), Some(("Burn".into(), 3)));
    ui.input(" B");
    let app = ui.app.clone();
    let typed = ui.cx.update(|cx| {
        let search = app.read(cx).editor().unwrap().read(cx).search_box();
        search.read(cx).value()
    });
    assert_eq!(typed, "Card B");

    // In the rename dialog.
    ui.in_editor(DeckEditor::rename);
    ui.press("cmd-a");
    ui.input("Bu");
    other.edit(|c| rename(c, &deck, "Burn 2"));
    other.edit(|c| decks::add_card(c, &deck, Board::Main, &card_id(2), 1).unwrap());
    ui.wait(62.);
    assert_eq!(ui.deck(), Some(("Burn 2".into(), 4)));
    ui.input("rnt");
    ui.press("enter");
    ui.wait(4.);
    assert_eq!(ui.deck(), Some(("Burnt".into(), 4)));
    other.sync();
    let there = decks::deck(&other.conn, &deck).unwrap().unwrap();
    assert_eq!(there.deck.name, "Burnt");
}

#[gpui_kit::test]
fn an_unchanged_name_is_not_written_back(cx: &mut TestAppContext) {
    let (mut ui, other, deck) = with_deck(cx);
    ui.in_editor(DeckEditor::rename);
    other.edit(|c| rename(c, &deck, "Burn 2"));
    ui.wait(62.);
    ui.press("enter");
    ui.wait(4.);
    assert_eq!(ui.deck(), Some(("Burn 2".into(), 2)));
}

#[gpui_kit::test]
fn buttons_change_what_is_there_now(cx: &mut TestAppContext) {
    let (mut ui, other, deck) = with_deck(cx);
    other.edit(|c| decks::add_card(c, &deck, Board::Main, &card_id(0), 2).unwrap());
    // It came in, but this click is on what was drawn before.
    ui.db(|c| core_sync::sync(c, &ui.fake.memory).unwrap());
    ui.click(&format!("inc-main-{}", card_id(0)));
    assert_eq!(ui.deck(), Some(("Burn".into(), 5)));
}

#[gpui_kit::test]
fn an_open_deck_deleted_elsewhere(cx: &mut TestAppContext) {
    let (mut ui, other, deck) = with_deck(cx);
    ui.in_editor(DeckEditor::rename);
    ui.press("cmd-a");
    ui.input("Better");
    other.edit(|c| decks::delete_deck(c, &deck).unwrap());
    ui.wait(62.);
    assert_eq!(ui.deck(), None);
    // The dialog is still there; using it does no harm.
    ui.press("enter");
    ui.wait(4.);
    assert_eq!(ui.deck(), None);
    ui.click("deck-back");
    assert_eq!(ui.decks(), [""; 0]);
    other.sync();
    assert!(decks::list_decks(&other.conn).unwrap().is_empty());
}

#[gpui_kit::test]
fn deleting_the_open_deck_reaches_the_list_and_the_server(cx: &mut TestAppContext) {
    let (mut ui, other, _) = with_deck(cx);
    ui.in_editor(DeckEditor::delete);
    ui.click("ok");
    assert_eq!(ui.decks(), [""; 0]);
    ui.wait(4.);
    assert_eq!(ui.fake.take(), ["sync"]);
    other.sync();
    assert!(decks::list_decks(&other.conn).unwrap().is_empty());
}

#[gpui_kit::test]
fn scrolling_survives_a_remote_change(cx: &mut TestAppContext) {
    let mut ui = signed_in(cx);
    let other = Other::new(&ui.fake);
    let app = ui.app.clone();
    ui.resize(900., 480.);
    ui.window
        .update(ui.cx, |_, _, cx| {
            app.update(cx, |app, cx| app.open_card(&card_id(0), None, cx));
        })
        .unwrap();
    ui.frame();
    let detail = ui.cx.update(|cx| app.read(cx).detail().unwrap());
    ui.cx
        .update(|cx| detail.read(cx).scroll().scroll_by(px(150.)));
    ui.frame();
    let top = |ui: &mut Ui| {
        ui.frame();
        ui.cx.update(|cx| {
            let top = detail.read(cx).scroll().logical_scroll_top();
            (top.item_ix, top.offset_in_item)
        })
    };
    assert_eq!(top(&mut ui), (0, px(150.)));
    other.edit(two_cards);
    ui.wait(62.);
    assert_eq!(ui.cx.update(|cx| detail.read(cx).owned()), 2);
    assert_eq!(top(&mut ui), (0, px(150.)));
}

/// The button must not push the search box out of the middle, nor fall off
/// the window.
#[gpui_kit::test]
fn the_button_fits_the_smallest_window(cx: &mut TestAppContext) {
    let mut ui = open(cx, Setup::default());
    for tab in ["1", "2", "3", "4"] {
        ui.press(&format!("cmd-{tab}"));
        for width in [780., 1280.] {
            ui.resize(width, 480.);
            let bounds = ui
                .window
                .update(ui.cx, |_, window, _| window.find("account").bounds())
                .unwrap();
            assert!(bounds.right() <= px(width - 8.), "{bounds:?}");
            assert!(bounds.left() > px(width - 60.), "{bounds:?}");
        }
    }
}

#[gpui_kit::test]
fn exporting_the_account(cx: &mut TestAppContext) {
    let mut ui = signed_in(cx);
    ui.click("account");
    ui.fake.take();
    ui.click("account-export");
    assert!(ui.cx.did_prompt_for_new_path());
    let path = ui.dir.join("export.json");
    ui.cx.simulate_new_path_selection(|_| Some(path.clone()));
    ui.frame();
    assert_eq!(ui.fake.take(), ["export"]);
    let saved: Export = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved.account.email, EMAIL);
    ui.sees("Your account data is saved as export.json.");

    // Offline, it says so; and choosing no file does nothing.
    ui.fake.set(|s| s.offline = true);
    ui.click("account-export");
    ui.cx.simulate_new_path_selection(|_| Some(path.clone()));
    ui.frame();
    ui.sees("Can't reach the server");
    ui.click("account-export");
    ui.cx.simulate_new_path_selection(|_| None);
    ui.frame();
    assert_eq!(ui.fake.take(), ["export"]);
    ui.sees_no("Can't reach the server");
}

/// Signed in with two cards, the dialog asking whether to delete the account.
fn deleting(cx: &mut TestAppContext) -> Ui<'_> {
    let mut ui = open(
        cx,
        Setup {
            signed_in: true,
            data: Some(two_cards),
            ..Setup::default()
        },
    );
    ui.click("account");
    ui.click("account-delete");
    ui.sees("This deletes the account me@example.com and everything the server keeps");
    ui.sees("Every device is signed out");
    ui.sees("stay on this computer and on your others");
    ui.sees("can't be undone");
    assert!(ui.has("account-delete-export"));
    ui.fake.take();
    ui
}

#[gpui_kit::test]
fn deleting_the_account_can_be_cancelled(cx: &mut TestAppContext) {
    let mut ui = deleting(cx);
    ui.click("account-delete-cancel");
    ui.sees("Last synced");
    assert!(ui.has("account-sign-out"));
    assert!(ui.signed_in());
    ui.wait(1.);
    assert_eq!(ui.fake.take(), [""; 0]);
}

#[gpui_kit::test]
fn deleting_the_account_signs_out(cx: &mut TestAppContext) {
    let mut ui = deleting(cx);
    ui.click("account-delete-confirm");
    assert_eq!(ui.fake.take(), ["delete token-0"]);
    assert!(!ui.signed_in());
    assert!(!ui.dir.join("token-key").exists());
    assert_eq!(ui.copies(), 2);
    // As after signing out.
    ui.sees("works without an account");
    let app = ui.app.clone();
    ui.cx.update(|cx| {
        let account = app.read(cx).account().read(cx);
        assert!(account.link().is_none());
        assert!(account.expired().is_none());
        assert!(!account.deleting());
    });
    ui.edit(two_cards);
    ui.leave_and_come_back();
    ui.wait(2000.);
    assert_eq!(ui.fake.take(), [""; 0]);
}

#[gpui_kit::test]
fn deleting_after_another_sign_in_deletes_nothing(cx: &mut TestAppContext) {
    let mut ui = deleting(cx);
    // The confirmation was for me@example.com; then another program signed
    // into b.
    sign_into_b(&ui.user, &ui.dir);
    ui.click("account-delete-confirm");
    ui.wait(1.);
    let log = ui.fake.take();
    assert!(!log.iter().any(|r| r.starts_with("delete")), "{log:?}");
    let link = ui.db(|c| account::current(c).unwrap()).unwrap();
    assert_eq!(link.account_id, account_b().id);
    assert!(ui.dir.join("token-key-b").exists());
}

#[gpui_kit::test]
fn deleting_the_account_offline(cx: &mut TestAppContext) {
    let mut ui = deleting(cx);
    ui.fake.set(|s| s.offline = true);
    ui.click("account-delete-confirm");
    assert_eq!(ui.fake.take(), ["delete token-0"]);
    ui.sees("Can't reach the server");
    assert!(ui.has("account-delete-confirm"));
    assert!(ui.signed_in());
    // Trying again works.
    ui.fake.set(|s| s.offline = false);
    ui.click("account-delete-confirm");
    assert_eq!(ui.fake.take(), ["delete token-0"]);
    assert!(!ui.signed_in());
}
