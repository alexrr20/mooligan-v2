# Installers and automatic updates: plan

Status on 31 December 2026: **built, and rehearsed on one Mac**. Nothing has been released yet, so this goes into the first release: whoever installs a plain zip would have to install again by hand to get updates.

Still open before friends get it:

- two-factor sign-in (D);
- the first run of the release workflow. Nothing of it has run on Windows and Linux yet, nor on GitHub's Macs;
- the rest of the rehearsal (E): a second Mac, Windows, Linux, and real releases.

## Goal

Friends install Scroll Rack once on Windows, macOS or Linux. After that, new versions download in the background and install with one click or at the next launch. Nobody loses decks, and it costs nothing.

**Not in scope:** Apple Developer ID and notarization, Windows code signing, app stores and package managers, updating the CLI. "Later" says what changes when these come.

## Decisions

| Decision | Why |
|---|---|
| [Velopack](https://docs.velopack.io), crate and `vpk` tool both pinned to 1.2.161 | One Rust API and one packaging tool for the three systems. The crate resolves with our dependencies. |
| Updates come from GitHub Releases of `alexrr20/scrollrack` | Public, free, and drafts stay invisible until they're published. |
| Pack ID `dev.scrollrack.desktop` | **Never `scrollrack`**, see "Risks". It can't change after the first release. |
| One universal Mac build (Apple silicon and Intel) | One download and one update channel. The cost is a bigger download and a longer build. |
| Ad hoc signing on macOS, none on Windows | Free. People get a warning on the first install at most, not on updates. |
| Never restart without being asked | Someone may be in the middle of a deck. |

## What people see

| | Install | First time |
|---|---|---|
| Windows | `Setup.exe`, no administrator rights | SmartScreen: "More info", then "Run anyway" |
| macOS | One line in Terminal, or the zip | Nothing with the Terminal line. With the zip: move the app to Applications, open it, then System Settings, Privacy & Security, "Open Anyway" |
| Linux | An AppImage, made executable | Nothing. Needs FUSE (`fusermount`) |

After that: "Update ready · Restart" in the title bar. If it's ignored, the update installs at the next launch.

## A. Protect the data first

Updates run migrations on people's only copy of their decks, so this comes before the updater.

- [x] **Copy the user database before migrating it.** In `migrate_user` (`crates/core/src/db.rs`), when an existing database is older than this build. Share the `VACUUM INTO` code with `back_up` in `sync/account.rs`, which is safe with WAL. Name it `user-before-update-<ms>.sqlite` and keep the 3 newest. Leave the `before-sign-in` copies alone.
- [x] **No copy, no migration.** If it can't be made (full disk), stop and say so. The database stays as it was.
- [x] **One process migrates at a time.** Read the version again inside the transaction: the CLI or a second window may have migrated meanwhile.
- [x] **Say what to do when the data is newer than the app.** `UserSchemaTooNew` only names version numbers today.
- [x] **Keep the sign-in token in a file on Mac releases.** Ad hoc signing gives every build a new identity, so the keychain would probably ask for a password after each update. `TokenStore::Files` exists already. Let `SCROLLRACK_TOKEN_STORE` also be set at compile time, like `SCROLLRACK_SERVER`, and set it to `file` for Mac releases. Windows and Linux keep the system's store.
- [x] Builds that use the keychain read a token file first if there is one, so a later switch doesn't sign anyone out.

Tests: an older database is copied and migrated; a failed copy leaves it untouched; the 4th copy removes the oldest; a token file is found by a keychain build.

## B. The updater in the app

- [x] **Startup.** `VelopackApp::build().run()` is the first line of `main()`, before `Args::parse()`: the installer starts the app with arguments of its own, which clap would refuse.
- [x] **`crates/desktop/src/updates.rs`**, built like `card_data.rs`: a global entity, blocking work in `background_spawn`, and a trait for the source so that tests use a fake one. States: not installed, idle, checking, downloading, ready, failed.
- [x] **When.** Shortly after launch, then about once a day while open. Downloads happen quietly; failures only show in Settings. Builds that Velopack didn't install (`cargo run`, the dev loop) have no updater and contact nobody.
- [x] **Title bar.** "Update ready · Restart", next to the settings and account buttons.
- [x] **Restart.** Use `wait_exit_then_apply_updates` and then `cx.quit()`, not `apply_updates_and_restart`, which ends the process at once. Queued settings and an unsaved deck name must be written first. The updater waits up to 60 seconds.
- [x] **Settings.** An "Updates" group: the version, "Check now", what happened last, and a switch "Update Scroll Rack automatically". The text says that GitHub is contacted. Off, only "Check now" does that.
- [x] **"Too old to sync".** On `FailureKind::Outdated`, check right away if updates are automatic, and show the update button with the message. If there's nothing yet, say that the update is on its way.
- [x] **When the user database can't be opened,** offer "Check for updates" on that screen. The switch is stored in that database, so nothing is checked on its own there. This is how a release with a broken migration gets fixed.
- [x] **After an update that changes the catalog's schema,** start the card data update by itself. Today `OpenError::Outdated` waits for a click, and the app can't be used until about 60 MB are in.
- [x] `SCROLLRACK_UPDATES` replaces the source with a folder or URL, for rehearsals.

Use the `animate` and `pick-ui-library` skills for the title bar button. Check it in both themes with an off-screen screenshot.

## C. Packaging and releases

- [x] **`tools/package.sh`**, used by CI and for rehearsals, so the pack ID and options are in one place.
- [x] **macOS.**
  - `bundle-macos.sh --universal` builds both processors and joins them with `lipo`. Without the flag it stays as it is.
  - Pack with `--signAppIdentity -`. Velopack adds its updater to the bundle, which breaks the signature our script made, so Velopack has to sign last.
  - CI unpacks the finished zip and runs `codesign --verify --deep --strict` on it.
- [x] **Windows.** `vpk pack` instead of the zip, with the same static C runtime. *Written, not run yet.*
- [x] **Linux.** `vpk pack` makes the AppImage. Keep building on `ubuntu-24.04`, which sets the oldest glibc. *Written, not run yet.*
- [x] **Workflow.** Add the Mac job. Download the previous release before packing, so that updates can be small; the first release has none. Put everything into one draft, as now, including the `releases.*.json` files: without them no app finds the update. *Written, not run yet.*
- [x] **`tools/install-macos.sh`.** Downloads `dev.scrollrack.desktop-osx-Portable.zip` from the latest release with `curl`, which adds no quarantine flag. Installs into `/Applications`, or `~/Applications` if that can't be written. Stops if Scroll Rack is open, and never touches its data.
- [x] **Checks in CI, before the draft is made.** Each packaged app answers `--version`. On Windows: put a marker file in `%LOCALAPPDATA%\scrollrack\data`, install silently, uninstall silently, and fail if the marker is gone. *Written, not run yet.*
- [x] Install steps in `README.md`, release steps in `DEPLOYING.md`.

## D. Lock down releases

Whoever can publish a release can run code on every friend's computer. Velopack compares a checksum, but it comes from the same place as the download.

- [ ] Two-factor sign-in on the GitHub account and everyone else who can write to the repository.
- [x] A ruleset for `v*` tags, so only the owner can create, move or delete them. It's called "Release tags"; admins can get past it, and the owner is the only one.
- [x] Pin the actions in `release.yml` to commits, and `vpk` to its version. Only the publish job can write.
- [x] Publishing stays a manual step.

## E. Rehearse, then release

First from a folder on this Mac (needs the .NET SDK for `vpk`), then with real GitHub releases before friends are told. "Rehearsing it" in [DEPLOYING.md](DEPLOYING.md#rehearsing-it) has the commands.

What the rehearsal on one Mac showed:

- The first update downloads the whole app (40 MB), as the zip doesn't come with the package that small updates start from. The ones after it are about 5 MB.
- The app opens again about a second after "Restart".
- With a database that couldn't be opened, Home only left the decks out, as if there were none. It now says what's wrong, like the other tabs.
- GitHub's API refused to list the releases: it answers 60 times an hour per address, and others behind the same VPN had used that up. The app now reads the lists out of the releases themselves, which doesn't take the API.

- [ ] 0.1.0 to 0.1.1 on each system: with "Restart", and by ignoring it and opening the app again. *Mac: done.*
- [ ] **On a second Mac:** install with the Terminal line and with the zip. Updating must bring no Gatekeeper warning, no keychain question, and no unexplained request to modify apps. This is the part that isn't proven yet.
- [x] Decks, settings and the sign-in are still there afterwards. Repeat with a version that adds a migration, and restore its copy once.
- [x] Pull the network during a download. Fill the disk before a migration.
- [x] Open a second copy of the app while an update waits: the first must not lose changes. On Windows, Velopack ends every open copy before it installs, so nothing is installed while another copy is open.
- [ ] Uninstall on Windows, install again, and find the decks still there.
- [ ] Release 0.1.0 to one friend per system, then 0.1.1 a few days later, then everyone.

If macOS does object to updates on the second Mac, Macs get "New version available" with the Terminal line instead, and the other systems go ahead.

## F. Changing the protocol

The server deploys on every push to `main`. If it accepted only its own version, merging any protocol change would stop everyone's sync until they update, which can take days. Sync engines such as [Zero](https://zero.rocicorp.dev/docs/schema) avoid this: the server keeps serving older apps, additions reach the server before the app, and removals leave the app before the server. Only apps that really can't follow are told to update.

That fits us, and is what the server does since version 8. Of the seven changes so far, six only added something (groups, banners, their position, public decks, brackets, categories). Only finish, which became part of what identifies a deck slot, would have broken older apps.

**Before the first release,** because it can't be changed in apps that are already out:

- [x] A test that an app ignores fields and lists it doesn't know in a `SyncResponse`. It does, and now has to.

**With the first protocol change after it** (8, categories):

- [x] **Accept a range.** Add `MIN_PROTOCOL_VERSION` to `crates/protocol`, and have `check_version` in `crates/server/src/http.rs` accept from there up to `PROTOCOL_VERSION`. Newer apps than the server are still refused: an older server would drop what it doesn't know. Extend the version tests in `crates/server/tests/accounts.rs`.
- [x] **Download everything once after the upgrade.** An older app skips a field it doesn't know but moves its cursor past the row, so the value would never arrive. The user database migration that adds the column also runs `UPDATE sync_state SET cursor = 0`. If friends' collections changed too, it makes the app read those again.
  - Leave the outbox and the epoch alone. A batch whose answer was lost is then sent again under the same id and counted once.
  - **Don't use `engine::reconcile` for this.** It drops that batch, which is only right after the server refused it. In a trial, 3 copies of a card became 5 that way. Setting the cursor to 0 kept 3, brought the missing field and kept an offline edit.
- [x] Keep both cases as tests: a skipped field arrives after the upgrade, and a lost answer is counted once.
- [x] Log the protocol version with each request, to see when nobody uses an old one any more. It says nothing about who it is.
- [x] Update the comment on `PROTOCOL_VERSION` and "Deploys" in `DEPLOYING.md`.

| Change | Example | What to do |
|---|---|---|
| Adds something older apps can ignore | A new field on a deck | Raise `PROTOCOL_VERSION`, leave the minimum. Merge, wait for the deploy, then publish the release. Nobody's sync stops |
| Removes something | A field that's no longer used | Release an app that doesn't need it. Once older versions are gone from the log, raise the minimum and remove it |
| Older apps would get it wrong | What identifies a slot, what a field means, a value they refuse | Have the server speak both for a while if that's reasonable, then treat the old way as a removal. Otherwise use the order below |

**When older apps have to be cut off,** keep the gap to minutes: tag the release from the branch, wait for the draft, merge with the minimum raised, wait for the deploy, and publish at once. Older apps say they're too old to sync and offer the update. Edits stay on the device and sync afterwards.

## Releasing a version

1. Raise the version in `crates/desktop/Cargo.toml`.
2. Tag `v<version>`. CI builds a draft.
3. Install the draft over the previous version on one computer.
4. Publish. Apps find it within a day.

**A bad release is fixed with a higher version, never by going back.** Older builds refuse a database that a newer one migrated. Unpublishing only helps those who haven't downloaded it.

**If the release needs a new `PROTOCOL_VERSION`,** follow "F. Changing the protocol" as well.

## Risks

| Risk | What prevents it |
|---|---|
| Uninstalling on Windows deletes everyone's decks: Velopack removes `%LOCALAPPDATA%\{packId}`, and our data is in `%LOCALAPPDATA%\scrollrack\data` | Pack ID `dev.scrollrack.desktop`, and the uninstall check in CI |
| A migration damages the database | The copy made before it (A) |
| A release can't open the database, so it can't update itself | "Check for updates" on the error screen (B) |
| A protocol change stops everyone's sync | The server accepts older versions; only breaking changes cut them off (F) |
| An app misses data it skipped while it was old | One full download after the upgrade (F) |
| A release crashes at launch, before it can check | The `--version` check in CI, and installing the draft first. Whoever has it must install again by hand |
| Someone publishes a malicious release | D. Not fully solved until we sign updates ourselves |
| The Mac app was opened from Downloads: macOS may run it from a read-only place, where it can't update | The Terminal line. Otherwise a message asking to move it to Applications |
| Antivirus flags the unsigned Windows app | Nothing for free. Tell friends |
| On a Linux computer with several users, another one makes `/var/tmp/velopack` first, where Velopack keeps downloads, and could swap the package | Nothing yet. Rare on friends' computers |

## Later

- **Apple Developer ID ($99 a year):** sign and notarize in CI and move new sign-ins to the keychain. It ships as a normal update.
- **Our own signature on updates:** check one in the app, with a key kept off GitHub. Worth doing before strangers install it.
- **Package managers:** builds for these leave the updater out.
