# Deploying the account server

The server runs on [Render](https://render.com): the container from the `Dockerfile` and a Postgres database, described by `render.yaml`. Email goes through Cloudflare Email Service, and Cloudflare also serves the domain's DNS.

Cost, from Render's pricing in December 2026: about $7 a month for the server and $6 for the database, plus $0.30 per GB of database storage. Email is billed by Cloudflare.

## 1. Email

1. Put the domain's DNS on Cloudflare.
2. In Cloudflare, onboard the domain for **Email Sending** (Email Service). Cloudflare adds the SPF and DKIM records itself.
3. Create an API token with the **Email Sending: Edit** permission, for that account only.
4. Note the account id (on the account's overview page) and choose the sender, e.g. `codes@yourdomain`.

## 2. Server and database

1. In Render: **New → Blueprint**, pick this repository. Render reads `render.yaml`.
2. It asks for `EMAIL_FROM`, `CLOUDFLARE_ACCOUNT_ID` and `CLOUDFLARE_API_TOKEN`. The rest is in the file; `AUTH_SECRET` is generated.
3. Apply. The first build takes a few minutes. The server creates its tables when it starts.
4. Check it: `curl https://mooligan-server.onrender.com/health` (the exact address is on the service's page) answers `ok`.

Region (`frankfurt` in the file) and database name can't change later; edit them before the first apply if needed.

## 3. Domain

1. In the service's **Settings → Custom Domains**, add e.g. `api.yourdomain`.
2. In Cloudflare DNS, add the CNAME Render shows, **DNS only** (grey cloud). Render issues the certificate. With Cloudflare's proxy in front, the client address arrives differently (see below), and Render can't renew the certificate as easily.
3. Optionally, in `render.yaml`, add `renderSubdomainPolicy: disabled` to the service, so that only the custom domain answers.

## 4. Client addresses

Rate limits count requests per address too. Behind Render's proxy, the connection comes from the proxy, so the server reads the client's address from a header: by default the last entry of `X-Forwarded-For`, which is what the proxy adds. Render doesn't document this, so check it once:

1. Set `LOG_FORWARDING_HEADERS=1` on the service (Environment), and wait for the deploy.
2. From your computer, send a request with a made-up address in it. It's refused before anything is counted or sent:

   ```
   curl -X POST https://api.yourdomain/v1/auth/code \
     -H 'x-mooligan-protocol: 1' -H 'content-type: application/json' \
     -H 'X-Forwarded-For: 203.0.113.7' -d '{"email":"x"}'
   ```

3. In the service's logs, find the `forwarding headers:` line. Compare it with your real address (e.g. from `curl https://ifconfig.me`):
   - `x-forwarded-for: ["203.0.113.7, <yours>"]` or `["<yours>"]`: the default (`CLIENT_IP_HOPS=1`) is right.
   - `["203.0.113.7, <yours>, <another>"]`: set `CLIENT_IP_HOPS=2`.
   - Yours isn't at the end, or only in another header: set `CLIENT_IP_HEADER` to that header if the proxy always sets it, and send a request with that header made up to check the proxy replaces it.
4. Remove `LOG_FORWARDING_HEADERS`: those lines hold addresses.

If this is wrong, every sign-in counts as coming from one address (the proxy's) and the per-address limits refuse everyone at once, or a client can pick its own address. The per-email limits and the daily email limit hold either way.

## 5. First sign-in

Without touching your own data:

```
export MOOLIGAN_SERVER=https://api.yourdomain
cargo run -p mooligan-cli -- --user-db /tmp/mooligan-test.sqlite account login
cargo run -p mooligan-cli -- --user-db /tmp/mooligan-test.sqlite account delete
```

Check that the email arrives quickly, and isn't in spam.

## 6. Building the apps

The apps use the server they were built with, unless `MOOLIGAN_SERVER` or `--server` says otherwise:

```
MOOLIGAN_SERVER=https://api.yourdomain cargo build --release -p mooligan-desktop -p mooligan-cli
```

Without it, the desktop app shows no account button, and the CLI asks for `--server`.

## Running it

### Deploys

Every push that changes the server's files (`buildFilter` in `render.yaml`) deploys. The new version starts, creates any new tables, and takes over once `/health` answers; until then the old one keeps serving. A failed deploy changes nothing.

Old and new versions run side by side for a moment, on the same database. So a migration must work with the version before it: add tables and columns, and only remove what the running version no longer uses, in a later release.

A change to the protocol that old apps can't follow means raising `PROTOCOL_VERSION`. Old apps then show "please update" and keep their data.

### Limits

Registration is open, so `EMAIL_DAILY_LIMIT` (500) caps the emails sent per day, to anyone. When it's reached, sign-ins wait until it resets, and the log says `the daily limit of … emails is reached`. Raise it if real use gets near it.

Each account can hold 2,000 decks and 200,000 collection entries and deck slots, 400,000 counting emptied ones, plus 1,000 groups with as many cards (`MAX_DECKS` and the others in `crates/protocol`). A device that goes past this keeps its data and says the account is full; removals still sync.

### Backups

Render keeps the database restorable to any point in the last 3 days (7 on a Pro workspace). Do a test restore once, before inviting anyone, so the steps are known:

1. In the database's **Recovery** page, restore to a time. This makes a new database; the old one keeps running.
2. Let your computer reach the new one: add your address to its **Access Control**, and use its external URL.
3. Run `psql "<external URL>" -f tools/after-restore.sql`. Devices then sync from the start: what the backup has wins, decks and entries it doesn't know come back from the devices that have them, and edits not yet synced are kept. That goes for who can see a deck too: one made private since the backup is public again. The script shows how to make them all private instead.
4. Delete again the accounts deleted after the restore point. The log has their ids (`deleted account <id>`); the script shows how.
5. Point the service's `DATABASE_URL` at the new database (its internal URL), and remove your address from its access list.
6. Once all is well, suspend or delete the old database.

For copies outside Render, the Recovery page also makes exports (kept 7 days), or use `pg_dump` with the external URL.

Render keeps logs for a limited time. To keep the `deleted account` lines longer, add a log stream.

### Accounts

Users can export what the server keeps (`mooligan account export`, or **Export account data** in the app) and delete their account (`mooligan account delete`, or **Delete account** in the app). Deleting removes every row of the account at once; devices keep their local data and are signed out.
