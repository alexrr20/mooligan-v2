# Deploying the account server

The server runs on [Railway](https://railway.com), on the Hobby plan: the container from the `Dockerfile` and a Postgres database, in one project. Email goes through Cloudflare Email Service, and Cloudflare also serves the domain's DNS.

Cost, from Railway's pricing in December 2026: $5 a month, which includes $5 of usage. Memory is $10 per GB a month, CPU $20 per vCPU, storage $0.15 per GB and outgoing traffic $0.05 per GB. The server uses about 10 MB of memory, so with few users the total should stay within the $5; check the usage page after the first week. Email is billed by Cloudflare.

The Free plan is only good for a trial: it has no custom domain for the server, no choice of region, and it sleeps when idle.

## 1. Email

1. Put the domain's DNS on Cloudflare.
2. In Cloudflare, onboard the domain for **Email Sending** (Email Service). Cloudflare adds the SPF and DKIM records itself.
3. Create an API token with the **Email Sending: Edit** permission, for that account only.
4. Note the account id (on the account's overview page) and choose the sender, e.g. `codes@yourdomain`.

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
   | `EMAIL_PROVIDER` | `cloudflare` |
   | `EMAIL_FROM` | the sender from step 1 |
   | `CLOUDFLARE_ACCOUNT_ID` | from step 1 |
   | `CLOUDFLARE_API_TOKEN` | from step 1 |
   | `EMAIL_DAILY_LIMIT` | `500` |
   | `CLIENT_IP_HEADER` | `x-real-ip` |
   | `CLIENT_IP_HOPS` | `1` |
   | `RUST_LOG` | `info` |

   Railway sets `PORT` itself. Seal `AUTH_SECRET` and `CLOUDFLARE_API_TOKEN` (**⋮ → Seal**) to hide them for good, after saving the secret in a password manager. Changing `AUTH_SECRET` ends sign-ins under way and resets the rate limits; signed-in devices stay.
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
2. From your computer, send a request with a made-up address in it. It's refused before anything is counted or sent. The protocol number must be the current `PROTOCOL_VERSION` (in `crates/protocol/src/lib.rs`), or no line is logged:

   ```
   curl -X POST https://api.yourdomain/v1/auth/code \
     -H 'x-scrollrack-protocol: 6' -H 'content-type: application/json' \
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

## Running it

### Deploys

Every push to the connected branch that changes the server's files (the watch paths) deploys. The new version starts, creates any new tables, and takes over once `/health` answers; until then the old one keeps serving. If it doesn't answer within 5 minutes, the deploy fails and the old version stays.

Old and new versions run side by side for a moment, on the same database. So a migration must work with the version before it: add tables and columns, and only remove what the running version no longer uses, in a later release.

A change to the protocol that old apps can't follow means raising `PROTOCOL_VERSION`. Old apps then show "please update" and keep their data.

### Limits

Registration is open, so `EMAIL_DAILY_LIMIT` (500) caps the emails sent per day, to anyone. When it's reached, sign-ins wait until it resets, and the log says `the daily limit of … emails is reached`. Raise it if real use gets near it.

Each account can hold 2,000 decks and 200,000 collection entries and deck slots, 400,000 counting emptied ones, plus 1,000 groups with as many cards (`MAX_DECKS` and the others in `crates/protocol`). A device that goes past this keeps its data and says the account is full; removals still sync.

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
