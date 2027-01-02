# Deploying the account server

The server runs on [Railway](https://railway.com), on the Hobby plan: the container from the `Dockerfile` and a Postgres database, in one project. Email goes through [Resend](https://resend.com), and Cloudflare serves the domain's DNS.

Cost, from Railway's pricing in December 2026: $5 a month, which includes $5 of usage. Memory is $10 per GB a month, CPU $20 per vCPU, storage $0.15 per GB and outgoing traffic $0.05 per GB. The server uses about 10 MB of memory, so with few users the total should stay within the $5; check the usage page after the first week. Email is free up to 100 a day and 3,000 a month, on Resend's free plan; the next one is $20 a month.

The Free plan is only good for a trial: it has no custom domain for the server, no choice of region, and it sleeps when idle.

## 1. Email

1. Put the domain's DNS on Cloudflare.
2. In Resend, add the domain, in the region **Ireland (eu-west-1)**. **Sign in to Cloudflare** there adds the DNS records by itself. If you add them by hand, any CNAME has to be **DNS only** (grey cloud).
3. Wait until Resend shows the domain as verified: usually minutes, at most 72 hours. Leave open and click tracking off.
4. Create an API key that can only send (**Sending access**), for that domain only.
5. Choose the sender, e.g. `codes@yourdomain`. It has to be on the verified domain.

The server can also send through Cloudflare Email Service, which needs the Workers Paid plan (about $5 a month, with 3,000 emails, then $0.35 per 1,000): cheaper than Resend once the free plan is too small. Onboard the domain for **Email Sending**, create an API token with only the **Email Sending: Edit** permission, and set `EMAIL_PROVIDER` to `cloudflare`, with `CLOUDFLARE_ACCOUNT_ID` and `CLOUDFLARE_API_TOKEN` instead of `RESEND_API_KEY`.

## 2. Server and database

Railway's settings are made in its dashboard. (Its config file, `railway.toml`, is deprecated.) Changes there are staged: nothing applies until you press **Deploy**.

### Database

1. In Railway, make a project on the Hobby plan, then **+ New → Database → PostgreSQL**. The steps below assume the service is called `Postgres`.
2. In its settings, set the region to **EU West (Amsterdam)**. Do it now: moving a database later means downtime.
3. Check that its image is Postgres 17, the version used in development, or newer.
4. Leave it private. It needs no public access except during a restore.
5. Turn on backups: see [Backups](#backups).

### Server

1. **+ New → GitHub Repo**, and pick this repository. Railway finds the `Dockerfile` by itself. The first deploy fails until the variables are set.
2. In the service's **Settings**:
   - Region: **EU West (Amsterdam)**, the same as the database.
   - Watch paths, so that only changes to the server deploy: `/Dockerfile`, `/Cargo.toml`, `/Cargo.lock`, `/crates/protocol/**`, `/crates/server/**`.
   - Healthcheck path: `/health`. It answers once the database does.
   - Draining time: 10 seconds, so that the old version can finish its requests.
   - Serverless: off. It would let the server sleep.
3. In **Variables**:

   | Variable | Value |
   |---|---|
   | `DATABASE_URL` | `${{Postgres.DATABASE_URL}}` |
   | `AUTH_SECRET` | the output of `openssl rand -hex 32` |
   | `EMAIL_PROVIDER` | `resend` |
   | `EMAIL_FROM` | the sender from step 1 |
   | `RESEND_API_KEY` | from step 1 |
   | `EMAIL_DAILY_LIMIT` | `90` |
   | `CLIENT_IP_HEADER` | `x-real-ip` |
   | `CLIENT_IP_HOPS` | `1` |
   | `RUST_LOG` | `info` |

   Railway sets `PORT` itself. Seal `AUTH_SECRET` and `RESEND_API_KEY` (**⋮ → Seal**) to hide them for good, after saving the secret in a password manager. Changing `AUTH_SECRET` ends sign-ins under way and resets the rate limits; signed-in devices stay.
4. **Deploy**. The first build takes a few minutes. The server creates its tables when it starts. It logs that the connection to Postgres isn't verified: that's expected, as it stays on Railway's private network.

### Spending

On the [usage page](https://railway.com/workspace/usage), under **Set Usage Limits**, set an email alert, e.g. at $5. A hard limit ($10 or more) bounds the bill, but reaching it takes the server and the database offline until you raise it.

## 3. Domain

Apps have the server's address built in, so set up your own domain before giving anyone an app. It's what lets you change hosts later.

1. In the service's **Settings → Public Networking**, press **+ Custom Domain** and enter e.g. `api.yourdomain`.
2. In Cloudflare DNS, add both records Railway shows: the CNAME, as **DNS only** (grey cloud), and the TXT that proves the domain is yours. Without the TXT, requests get a 404. With Cloudflare's proxy in front, the client address arrives differently (see below).
3. Wait for the green check; the certificate can take an hour.
4. Check it: `curl https://api.yourdomain/health` answers `ok`.

## 4. Client addresses

Rate limits count requests per address too. Behind Railway's proxy, the connection comes from the proxy, so the server reads the client's address from a header. Railway documents `X-Real-IP` for this, but not whether it replaces one the client sent, so check it once, before inviting anyone:

1. Set `LOG_FORWARDING_HEADERS=1` in the service's variables, and deploy.
2. From your computer, send a request with a made-up address in it. It's refused before anything is counted or sent. The protocol number must be one the server accepts, such as the current `PROTOCOL_VERSION` (in `crates/protocol/src/lib.rs`), or no line is logged:

   ```
   curl -X POST https://api.yourdomain/v1/auth/code \
     -H 'x-scrollrack-protocol: 8' -H 'content-type: application/json' \
     -H 'X-Real-IP: 203.0.113.7' -H 'X-Forwarded-For: 203.0.113.7' -d '{"email":"x"}'
   ```

3. In the service's logs, find the `forwarding headers:` line. Compare it with your real address (e.g. from `curl https://ifconfig.me`):
   - `x-real-ip: ["<yours>"]`: the settings above are right.
   - `x-real-ip` has the made-up address last or alone: it can't be trusted. Look at `x-forwarded-for`. If your address is its last entry, set `CLIENT_IP_HEADER=x-forwarded-for`; if one more address follows yours, also set `CLIENT_IP_HOPS=2`.
   - Neither works: use another header only if the proxy always sets it, and send a request with that header made up to check the proxy replaces it.
4. Remove `LOG_FORWARDING_HEADERS` and deploy: those lines hold addresses.

If this is wrong, every sign-in counts as coming from one address (the proxy's) and the per-address limits refuse everyone at once, or a client can pick its own address. The per-email limits and the daily email limit hold either way.

## 5. First sign-in

Without touching your own data:

```
export SCROLLRACK_SERVER=https://api.yourdomain
cargo run -p scrollrack-cli -- --user-db /tmp/scrollrack-test.sqlite account login
cargo run -p scrollrack-cli -- --user-db /tmp/scrollrack-test.sqlite account delete
```

Check that the email arrives quickly, and isn't in spam.

## 6. Building the apps

The apps use the server they were built with, unless `SCROLLRACK_SERVER` or `--server` says otherwise:

```
SCROLLRACK_SERVER=https://api.yourdomain cargo build --release -p scrollrack-desktop -p scrollrack-cli
```

Without it, the desktop app shows no account button, and the CLI asks for `--server`.

On a Mac, `tools/bundle-macos.sh` builds `target/bundle/Scroll Rack.app`, with `https://api.scrollrack.dev` unless `SCROLLRACK_SERVER` says otherwise. It's for that Mac only, and doesn't update itself. What others install is made as in [Releasing the app](#releasing-the-app).

Release builds keep their data in the system's place for it (`~/Library/Application Support/Scroll Rack` on macOS), debug builds in `data/` (`crates/core/src/dirs.rs`).

## Running it

### Deploys

Every push to the connected branch that changes the server's files (the watch paths) deploys. The new version starts, creates any new tables, and takes over once `/health` answers; until then the old one keeps serving. If it doesn't answer within 5 minutes, the deploy fails and the old version stays.

Old and new versions run side by side for a moment, on the same database. So a migration must work with the version before it: add tables and columns, and only remove what the running version no longer uses, in a later release.

Every change to the protocol raises `PROTOCOL_VERSION`, and the server has to be deployed before the app that needs it is published: it refuses apps newer than itself. Apps from `MIN_PROTOCOL_VERSION` on keep syncing, and each request's line in the log ends with its version, which tells when the old ones are gone.

A change that old apps can't follow means raising `MIN_PROTOCOL_VERSION` too. Old apps then say that they're too old to sync, get the update if there is one, and keep their data. Publish that at once: see "Changing the protocol" in [UPDATES_PLAN.md](UPDATES_PLAN.md).

### Limits

Registration is open, so `EMAIL_DAILY_LIMIT` (90; 500 if unset) caps the emails sent per day, to anyone. When it's reached, sign-ins wait until it resets, and the log says `the daily limit of … emails is reached`. If real use gets near it, move to a paid plan and raise it: Resend's free plan refuses more than 100 a day. Its month allows 3,000, which 90 a day stays under: at most 2,880, as up to 32 of the server's days (see below) can overlap a month.

Resend's day starts at midnight UTC and the server's with the first email, so a burst can still reach Resend's limit first. Sign-ins then say the email couldn't be sent, and the log says `daily_quota_exceeded`.

Each account can hold 2,000 decks and 200,000 collection entries and deck slots, 400,000 counting emptied ones, categories for 200,000 cards in decks, plus 1,000 groups with as many cards (`MAX_DECKS` and the others in `crates/protocol`). A device that goes past this keeps its data and says the account is full; removals still sync.

### Backups

Hobby databases start without any backups. In the database's **Backups** tab, turn on:

- **Point-in-time recovery** (**Enable PITR**): restores to any moment of about the last 4 weeks, starting when it's turned on. It copies the database's changes to a bucket, billed as usage. Railway's docs don't say whether Hobby has it. If the button isn't there, the daily backups are what you have, and a restore can lose up to a day of what the server got; devices send back what they still have.
- The **Daily** and **Weekly** schedules, kept 6 and 27 days.

Do a test restore once, before inviting anyone, so the steps are known. Always restore into a new service: the server must not use a restored database before step 3.

1. In the **Backups** tab, pick a time and press **Restore to this moment**, or on a scheduled backup, **⋮ → Restore into new service**. Then **Deploy** the staged change. This makes a new database; the old one keeps running.
2. Let your computer reach the new one: in its **Settings → Networking**, add **Public Access**. Its address is then in the variable `DATABASE_PUBLIC_URL`.
3. Run `psql "<DATABASE_PUBLIC_URL>" -f tools/after-restore.sql`. Devices then sync from the start: what the backup has wins, decks and entries it doesn't know come back from the devices that have them, and edits not yet synced are kept. That goes for who can see a deck too: one made private since the backup is public again. The script shows how to make them all private instead.
4. Delete again the accounts deleted after the restore point. The log has their ids (`deleted account <id>`); the script shows how.
5. Remove the public access. In the server's variables, point `DATABASE_URL` at the new database (`${{<its name>.DATABASE_URL}}`), and deploy.
6. Turn on the new database's backups: a restored one doesn't have point-in-time recovery.
7. Once all is well, delete the old database. For a test restore, skip step 5's change to `DATABASE_URL`, and delete the new one instead.

For copies outside Railway, use `pg_dump` with the public address, and remove the public access afterwards.

Hobby keeps logs for 7 days, less than the backups go back. Save the `deleted account` lines somewhere else every week, or restoring an older backup brings deleted accounts back with no record of which.

### Accounts

Users can export what the server keeps (`scrollrack account export`, or **Export account data** in the app) and delete their account (`scrollrack account delete`, or **Delete account** in the app). Deleting removes every row of the account at once; devices keep their local data and are signed out.

## Releasing the app

Installed apps look for a new version on the [releases page](https://github.com/alexrr20/scrollrack/releases) shortly after they start and then once a day. **Whoever can publish there runs code on the computer of everyone who has the app**, so everyone who can write to the repository needs two-factor sign-in. Only its admins can make or move `v*` tags (the ruleset "Release tags").

1. Raise the version in `crates/desktop/Cargo.toml`, run `cargo update -p scrollrack-desktop` so that `Cargo.lock` has it too, and merge that.
2. Tag it: `git tag v0.1.1 && git push origin v0.1.1`. The workflow (`.github/workflows/release.yml`) packages the app for the three systems, checks that each package starts, and puts them all in a draft release. If the tag doesn't match the version, it stops.
3. Download the draft on one computer and install it over the previous version. Check that the app opens, with the decks still there.
4. Publish the draft with **Set as the latest release**, not as a pre-release: apps only look at the latest one. They have the new version within a day.

Leave all the files in the release, also in older ones, and don't rename its tag. The `.nupkg` files are what apps update from. The small ones (`-delta`) lead from one version to the next, so an app that's a few versions behind needs those in between. Apps only find them through `releases.win.json`, `releases.osx.json` and `releases.linux.json`, in the release that GitHub calls the latest and those before it.

**Never go back to an older version.** Older apps refuse a database that a newer one has changed. Fix a bad release with a higher version. Unpublishing it only helps those who don't have it yet.

If a release can't open the user database, its error screen has "Check for updates", so the next release can still fix it. If it doesn't even start, people have to install the next one by hand.

### Restoring the decks from before an update

Before the app changes the user database for a new version, it copies it to `user-before-update-<time>.sqlite`, next to it, and keeps the last 3 copies. The folder is in the [README](../README.md#your-decks-and-collection). To go back to one:

1. Quit Scroll Rack.
2. Move `user.sqlite`, and `user.sqlite-wal` and `user.sqlite-shm` if they're there, somewhere else. All three: the copy would be damaged by a `-wal` file that isn't its own.
3. Copy `user-before-update-<time>.sqlite` to `user.sqlite`.
4. Open Scroll Rack in a version that can read it: the same one brings it up to date again.

What was changed after the copy is lost, unless it was synced: then it comes back from the account.

### Rehearsing it

`tools/package.sh` makes the same packages for the system it runs on, in `target/releases`. It needs the .NET SDK, and `tools/package.sh --vpk` once. If an older version is still in that folder, the new one also gets the small update from it. Installed apps take their updates from there if `SCROLLRACK_UPDATES` says so:

```
tools/package.sh                                    # the version that's installed first
SCROLLRACK_ZIP="file://$PWD/target/releases/dev.scrollrack.desktop-osx-Portable.zip" sh tools/install-macos.sh
# Raise the version, then:
tools/package.sh
open -n "/Applications/Scroll Rack.app" --env "SCROLLRACK_UPDATES=$PWD/target/releases"
```

Without your own data, add `--args --db <file> --user-db <file>`. An app that was restarted for the update doesn't have the variable any more, and asks GitHub again.
