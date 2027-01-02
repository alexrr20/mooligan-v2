# Accounts and sync: plan

Plan for roadmap step 4. Status: **milestones A to D are built, and E is ready to deploy** (December 2026). What's left of E needs accounts and a domain: see "Before going live".

Decided: our own sync endpoint instead of Electric, sign-in by email code, registration open to anyone, hosting on Railway with email through Resend. How to deploy is in [DEPLOYING.md](DEPLOYING.md).

## Goal

Sign in on two computers and have decks and collection match, including edits made offline on both. Without an account, nothing changes: no prompts, no network calls.

**In scope:** server, sign-in, sync of decks and collection, CLI and desktop support, data export, account deletion.

**Not in scope:** friends, trades, public profiles and usernames (steps 5 and 6; friends and usernames are now built, see the Social features section of [ARCHITECTURE.md](ARCHITECTURE.md)), iOS, syncing the catalog or prices.

## Why not a queue and Electric

The first design had a `pending_mutations` queue for writes and ElectricSQL for reads.

### 1. Compare with the last synced state instead of queueing mutations

The client keeps a copy of the last server state it saw (the *base*). What needs sending is the difference between the local tables and the base.

- The write functions in `decks` and `collection` don't change, so no write path can forget to queue something.
- Repeated edits collapse by themselves. Adding and removing a card sends nothing.
- The first upload isn't a special case: the base is empty, so everything is a difference.
- Nothing piles up for people who never sign in.

### 2. One sync endpoint instead of Electric

`POST /sync` applies the client's changes and returns everything that changed since its cursor, in one database transaction.

- The client must know whether the rows it receives already include its own last push. One transaction answers that directly. Electric shapes cover a single table each, so decks, deck cards and collection would be three streams to reconcile.
- Electric still needs our own write API, our own auth proxy and a Rust client. The one Rust crate we found is third-party and was last updated in December 2024.
- What we give up: live push. Devices would see each other's changes when they next sync, not instantly. Live updates can be added later without changing the merge.

## How sync works

### Row identity

Two offline devices can add the same card and create two different row ids for one slot. So sync identifies rows by what they are, and slot row ids stay private to each device:

| Data | Identity |
|---|---|
| Deck | its UUID |
| Deck card | deck, board, printing |
| Categories of a card in a deck | deck, Oracle id |
| Collection entry | printing, finish, condition, language |
| Group | its UUID |
| Card in a group | group, printing, finish, condition, language |

### Conflicts

| Data | Rule | Example |
|---|---|---|
| Collection quantity | Differences add up, never below 0 | Laptop adds 2, desktop adds 1: total 3 |
| Deck card quantity | Last write to reach the server wins, per slot | Both set 4 copies: 4, not 8 |
| Deck name, format, description, banner with its position, whether it's public | Last write to reach the server wins, per field (a banner and its position are one) | Rename on one, change format on the other: both kept |
| Categories of a card in a deck | Last write to reach the server wins, all of the card's at once | One adds *Ramp*, the other *Removal*: the later one |
| Group name, quantity in a group | As for decks | |
| Deleted deck or group | Delete wins over edits | |

"Last" means order of arrival, so a wrong device clock can't win. The cost: an old offline edit that arrives late overrides a newer one to the same deck slot.

The collection rule replaces last-write-wins per row, which would lose one of the two additions above.

A group of owned cards can't hold more copies than the collection. The server doesn't check that. Each device does after merging, and what it takes out is an edit like any other, sent next.

### One sync round

1. In a local transaction, compute the differences and save them in the outbox with a random batch id.
2. Send the batch and the cursor. The local database isn't locked during the request.
3. The server locks the account's row, skips the batch if its id was already applied, otherwise applies it and raises the account's version. It returns rows with a version above the cursor, in pages.
4. In one local transaction, the client adds the sent batch to the base, merges the returned rows, saves the cursor and clears the outbox.

If the response is lost, the client resends the same batch and the server doesn't apply it twice. Edits made during the request are kept:

```
collection: local = remote + (local - base)      then base = remote
deck slot:  local = remote if local == base      then base = remote
```

Randomized tests check this with several devices, lost requests and responses, paging and edits made mid-request, against an in-memory server and the real one.

The first round after signing in only asks. With an empty base, this device's older copy of a deck would look new and overwrite the account's.

### After a restore

A server restored from a backup is behind its devices. Their cursors point past its versions, so they would miss new changes. Their bases say the server has rows it lost, so they would never send those rows again.

- Each answer carries an *epoch*, and each request the epoch its cursor came from. A request with an old epoch is refused with `resync`, and nothing in it is applied. The epoch has a half for the server and one for the account; `tools/after-restore.sql` changes the server's, so every account's epoch changes.
- If that script is forgotten, a cursor past the account's version shows the same thing. The server refuses it with `resync` too and changes the account's half itself, so the account's other devices hear of it. Only that account's: anyone signed in can send any cursor, and must not make everyone else sync from the start.
- On `resync`, the client asks for everything from cursor 0, merges it as usual, then drops base rows the server didn't send. Those rows then look new and are sent again, unless they were removed on the device.

The result: what the backup has wins, since restoring is how damage such as a mass removal gets undone. Decks and entries the backup doesn't know at all come back from the devices that have them, and edits not yet synced are kept. Nothing is doubled.

### First sign-in

- **Only one side has data:** copy it to the other, no question asked.
- **Both have decks or groups:** keep all of them. After *Use the account's* below, groups of owned cards only keep what's in the account's collection.
- **Both have a collection:** ask. *Combine* adds the quantities; *Use the account's* replaces the local collection. The dialog must say that combining two copies of the same collection doubles it.
- The local user database is backed up first.

Signing out keeps local data and the base, so signing back into the same account resumes instead of combining again. Signing into a different account starts from an empty base and asks as above.

### Local schema (`USER_SCHEMA_V2`)

- `sync_collection`, `sync_decks`, `sync_deck_cards`: the base, keyed by the identities above.
- `sync_groups`, `sync_group_cards` (`USER_SCHEMA_V5`): the same for groups.
- `sync_deck_categories` (`USER_SCHEMA_V14`): the same for the categories of decks' cards.
- `sync_outbox`: the batch in flight, at most one.
- `sync_state`: account, server, cursor, last sync time.

## Server

New crates: `crates/protocol` (request and response types shared by client and server) and `crates/server` (Axum, Postgres through `sqlx`).

| Table | Purpose |
|---|---|
| `users` | id, email, version counter |
| `sessions` | one per device: token hash, device name, last used |
| `login_codes` | code hash, expiry, attempts |
| `rate_limits` | counters per address and IP, as hashes |
| `applied_batches` | batch ids already applied, per user |
| `decks`, `deck_cards`, `deck_categories`, `collection_cards`, `card_groups`, `group_cards` | user data with `user_id` and `version` |
| `deck_views`, `deck_likes`, `deck_comments` | what others did with a public deck; not synced |

- Removed cards stay as rows marked deleted, so other devices learn about the removal. Cards that were never there leave no row.
- The server has no card catalog. It checks shape and limits (valid ids, known finishes and boards, maximum quantity and batch size), not whether a card exists. Clients already cope with cards missing from their catalog.
- Every query is scoped by the user id from the session, never from the request body.
- **Limits per account**, as registration is open: 2,000 decks, 20,000 decks made including deleted ones, 200,000 deck slots and collection entries, and 400,000 of each counting emptied ones; 1,000 groups, 10,000 made, and as many cards in them as in decks. Removing cards that were never there leaves nothing behind. A batch that would grow past one is refused as a whole with `account_full`. The device drops that batch, says the account is full, and works out its changes again next time, so removals get through.
- A deleted deck or group keeps only its id and the deleted mark; its cards are removed.

### Account data

- `GET /v1/export`: the account, its devices, decks, collection and groups, and the comments and likes it gave, as JSON.
- `DELETE /v1/account`: removes every row of the account in one transaction. Devices are signed out and keep their local data. The log records the account id, so that a restore from an older backup can delete it again.

### Sign-in

A one-time code by email. It works the same in the CLI, on desktop and later on iOS, with no passwords to store or reset. The server can send through Resend or Cloudflare; in development it prints the code.

- Codes are short-lived, single-use and limited in attempts. Requests are rate-limited per email and per IP, and responses don't reveal whether an account exists.
- Each device gets a random token. The server stores only its hash; the client keeps it in the OS keychain.
- Users can list their devices and sign any of them out.

## Running it locally

```
cp .env.example .env                          # points debug builds at the local server
docker compose up --build                     # server on :8787, Postgres
docker compose logs server | grep 'sign-in code'
cargo run -p scrollrack-cli -- account login
cargo run -p scrollrack-desktop
tools/test-server.sh                          # the server's tests, with a throwaway Postgres
```

Debug builds of the apps read `.env` from the current directory or one above it; variables already set win. Release builds ignore it.

Server settings are described in `crates/server/src/config.rs`. `SCROLLRACK_TOKEN_STORE=file` keeps tokens in files instead of the keychain. Setting `SCROLLRACK_SERVER` while building makes that server the default of the build.

## Milestones

- **A. Sync engine in the core.** *Done.*
- **B. Server.** *Done.*
- **C. Accounts and CLI.** *Done:* `scrollrack account login|logout|status|devices` and `scrollrack sync`.
- **D. Desktop.** *Done.* Syncs on start, on window focus, 3 seconds after an edit, and every minute while open.
- **E. Going live.** *Built:*
  - account deletion and export, in the CLI and the app;
  - storage limits per account and a daily cap on emails (`EMAIL_DAILY_LIMIT`);
  - recovery from a restored backup;
  - a setting for proxies that add to the client-address header (`CLIENT_IP_HOPS`) and a way to check it;
  - the `Dockerfile` and [DEPLOYING.md](DEPLOYING.md).

### Before going live

These need accounts, a domain and a deploy; [DEPLOYING.md](DEPLOYING.md) has the steps.

- Set up the server and database on Railway; add the domain.
- Verify the sending domain in Resend and send a real email. Only a fake mail server was tested.
- Check that Railway's proxy replaces an `X-Real-IP` header the client made up. Railway doesn't document it.
- Check that the Hobby plan has point-in-time recovery, and turn on backups.
- Do one test restore, with `tools/after-restore.sql`.
- Build the apps with the server's address.

*Done when:* two real computers sync over the internet, and a deleted account leaves no rows in the live database. Tests check the latter on a test database.

## Risks

- **Doubled collections** if someone combines two copies of the same list. Handled by the dialog text and the backup.
- **Accidental mass removal:** *Import → Replace* on one device removes cards everywhere. Server backups cover it at first; an undo could come later.
- **Old app versions** after a protocol change. Every request carries a protocol version, and the server can answer "please update" without harming local data.
- **Locked out by someone else:** asking for codes for another person's address uses up that address's limit, so new sign-ins wait. Devices already signed in aren't affected.

## Hosting

Railway runs the server and Postgres, on its Hobby plan: $5 a month including $5 of usage, which should cover a few users, always on, in Amsterdam. Backups have to be turned on; with point-in-time recovery they reach back about 4 weeks. The alternatives were Render (about $13 a month plus storage, restorable to any point in the last 3 days without setup), Cloudflare Containers with Neon Postgres (from $5, two providers, slow first request after sleeping) and an own server (from about €5.50 plus VAT, backups and updates up to us). Cloudflare handles DNS. Resend sends the email, as its free plan is enough for a few users; Cloudflare's email needs a paid plan. Prices are from the providers' pages in December 2026.
