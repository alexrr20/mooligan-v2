//! `scrollrack friends …`

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand, ValueEnum};
use rusqlite::Connection;
use scrollrack_core::friends::{self, Snapshot};
use scrollrack_core::sync::protocol::validate::normalize_username;
use scrollrack_core::sync::protocol::{
    ErrorBody, ErrorCode, FriendRequest, ProfileUpdate, RequestOutcome, Visibility,
};
use scrollrack_core::sync::{ApiError, Error, TokenStore, account};

use crate::account::{connect, explain, time};
use crate::collection::{SortArg, list_options, print_entry};
use crate::group::{pick_group, print_groups};

#[derive(Args)]
pub struct FriendsArgs {
    #[command(subcommand)]
    command: Option<FriendsCommand>,
    /// Without a command: show what was last fetched, without the network.
    #[arg(long)]
    offline: bool,
}

#[derive(Subcommand)]
pub enum FriendsCommand {
    /// Your username and visibility, friends, requests and blocked people
    /// (the default).
    List {
        /// Show what was last fetched, without the network.
        #[arg(long)]
        offline: bool,
    },
    /// Pick or change your username, which people add you by.
    Username { name: String },
    /// Who may see your collection and its groups.
    Visibility {
        #[arg(value_enum)]
        visibility: VisibilityArg,
    },
    /// Send a friend request (or accept theirs, if they asked first).
    Add { username: String },
    /// Accept someone's friend request.
    Accept { username: String },
    /// Decline someone's friend request, or cancel yours.
    Decline { username: String },
    /// Stop being friends.
    Remove { username: String },
    /// Block a friend, or someone you have a request from or to. They
    /// aren't told.
    Block { username: String },
    /// Stop blocking someone.
    Unblock { username: String },
    /// A friend's collection, if they share it, optionally filtered by a
    /// search query (same as `scrollrack collection list`).
    Collection {
        username: String,
        #[arg(allow_hyphen_values = true)]
        query: Option<String>,
        /// Only one of their groups: its name, id, or unambiguous id prefix.
        #[arg(long)]
        group: Option<String>,
        #[arg(long, value_enum, default_value_t = SortArg::Name)]
        sort: SortArg,
        #[arg(long, default_value_t = 200)]
        limit: usize,
        /// Use the copy last fetched, without the network.
        #[arg(long)]
        offline: bool,
    },
    /// The groups in a friend's collection, if they share it.
    Groups {
        username: String,
        /// Use the copy last fetched, without the network.
        #[arg(long)]
        offline: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
pub enum VisibilityArg {
    /// Nobody else.
    Private,
    /// Every friend.
    Friends,
}

pub fn run(conn: &Connection, tokens: &TokenStore, args: &FriendsArgs) -> Result<()> {
    // Friends need an account; signed out, nothing here goes near the
    // network.
    if account::current(conn)?.is_none() {
        return Err(explain(Error::SignedOut));
    }
    let list = FriendsCommand::List {
        offline: args.offline,
    };
    match args.command.as_ref().unwrap_or(&list) {
        FriendsCommand::List { offline } => {
            let snapshot = if *offline {
                cached(conn)?
            } else {
                refresh(conn, tokens)?
            };
            print_snapshot(&snapshot, *offline);
        }
        FriendsCommand::Username { name } => {
            let name = wanted(name)?;
            let update = ProfileUpdate {
                username: Some(name),
                ..Default::default()
            };
            let profile = connect(conn, tokens)?.update_profile(&update)?;
            println!(
                "your username is {}",
                profile.username.as_deref().unwrap_or("-")
            );
            refresh_after(conn, tokens)?;
        }
        FriendsCommand::Visibility { visibility } => {
            let visibility = match visibility {
                VisibilityArg::Private => Visibility::Private,
                VisibilityArg::Friends => Visibility::Friends,
            };
            let update = ProfileUpdate {
                collection_visibility: Some(visibility),
                ..Default::default()
            };
            let profile = connect(conn, tokens)?.update_profile(&update)?;
            println!("{}", visibility_text(profile.collection_visibility));
            refresh_after(conn, tokens)?;
        }
        FriendsCommand::Add { username } => {
            let name = wanted(username)?;
            let outcome = connect(conn, tokens)?.send_friend_request(&name)?;
            match outcome {
                RequestOutcome::Sent => println!("sent {name} a friend request"),
                RequestOutcome::Friends => {
                    println!("{name} had asked you already: you're friends now")
                }
                RequestOutcome::AlreadyFriends => println!("you and {name} are friends already"),
                RequestOutcome::Unknown => {
                    println!("sent; the server's answer is new to this version")
                }
            }
            refresh_after(conn, tokens)?;
        }
        FriendsCommand::Accept { username } => {
            let snapshot = refresh(conn, tokens)?;
            let (id, name) = find(username, &[&snapshot.incoming], "no friend request from")?;
            connect(conn, tokens)?.accept_friend_request(&id)?;
            println!("you and {name} are friends now");
            refresh_after(conn, tokens)?;
        }
        FriendsCommand::Decline { username } => {
            let snapshot = refresh(conn, tokens)?;
            let (id, name) = find(
                username,
                &[&snapshot.incoming, &snapshot.outgoing],
                "no friend request from or to",
            )?;
            connect(conn, tokens)?.delete_friend_request(&id)?;
            if snapshot.incoming.iter().any(|r| r.id == id) {
                println!("declined {name}'s friend request");
            } else {
                println!("cancelled your friend request to {name}");
            }
            refresh_after(conn, tokens)?;
        }
        FriendsCommand::Remove { username } => {
            let snapshot = refresh(conn, tokens)?;
            let (id, name) = find_friend(&snapshot, username)?;
            connect(conn, tokens)?.remove_friend(&id)?;
            println!("you and {name} are no longer friends");
            refresh_after(conn, tokens)?;
        }
        FriendsCommand::Block { username } => {
            let snapshot = refresh(conn, tokens)?;
            let (id, name) = match find_friend(&snapshot, username) {
                Ok(found) => found,
                Err(_) => find(
                    username,
                    &[&snapshot.incoming, &snapshot.outgoing],
                    "not a friend, and no friend request from or to",
                )?,
            };
            connect(conn, tokens)?.block(&id)?;
            println!("blocked {name}");
            refresh_after(conn, tokens)?;
        }
        FriendsCommand::Unblock { username } => {
            let snapshot = refresh(conn, tokens)?;
            let wanted = wanted(username)?;
            let Some(person) = snapshot.blocked.iter().find(|b| b.username == wanted) else {
                bail!("you don't block {wanted}");
            };
            connect(conn, tokens)?.unblock(&person.id)?;
            println!("unblocked {}", person.username);
            refresh_after(conn, tokens)?;
        }
        FriendsCommand::Collection {
            username,
            query,
            group,
            sort,
            limit,
            offline,
        } => {
            let (id, name) = find_sharing(conn, tokens, username, *offline)?;
            let opts = list_options(query.as_deref(), *sort, *limit);
            let page = match group {
                Some(group) => {
                    let see = format!("scrollrack friends groups {name}");
                    let group = pick_group(&friends::groups(conn, &id)?, group, &see)?;
                    friends::group_cards(conn, &id, &group.id, &opts)?
                }
                None => friends::collection(conn, &id, &opts)?,
            };
            for e in &page.entries {
                print_entry(e);
            }
            eprintln!("{} of {} entries", page.entries.len(), page.total);
        }
        FriendsCommand::Groups { username, offline } => {
            let (id, name) = find_sharing(conn, tokens, username, *offline)?;
            let groups = friends::groups(conn, &id)?;
            if groups.is_empty() {
                eprintln!("{name} has no groups");
            } else {
                print_groups(&groups);
            }
        }
    }
    Ok(())
}

/// Fetch the latest from the server; what it then has.
fn refresh(conn: &Connection, tokens: &TokenStore) -> Result<Snapshot> {
    friends::refresh_account(conn, tokens).map_err(explain)?;
    cached(conn)
}

/// After an action, so what's kept here shows it.
fn refresh_after(conn: &Connection, tokens: &TokenStore) -> Result<()> {
    refresh(conn, tokens)
        .map(drop)
        .context("done, but the friends list couldn't be fetched again")
}

/// What was last fetched.
fn cached(conn: &Connection) -> Result<Snapshot> {
    friends::snapshot(conn)?.context("nothing fetched yet; run `scrollrack friends` online first")
}

/// An error worded like the server's.
fn refused(code: ErrorCode) -> ApiError {
    ApiError::Server(ErrorBody {
        code,
        message: String::new(),
    })
}

/// A username as typed, as it's stored.
fn wanted(username: &str) -> Result<String> {
    // Not a username at all: nobody has it, but say why.
    normalize_username(username).ok_or_else(|| refused(ErrorCode::InvalidUsername).into())
}

/// The id and username of the person named `username` in `lists`.
fn find(username: &str, lists: &[&[FriendRequest]], missing: &str) -> Result<(String, String)> {
    let wanted = wanted(username)?;
    lists
        .iter()
        .flat_map(|l| l.iter())
        .find(|r| r.username == wanted)
        .map(|r| (r.id.clone(), r.username.clone()))
        .with_context(|| format!("{missing} {wanted}"))
}

fn find_friend(snapshot: &Snapshot, username: &str) -> Result<(String, String)> {
    let wanted = wanted(username)?;
    snapshot
        .friends
        .iter()
        .find(|f| f.username == wanted)
        .map(|f| (f.id.clone(), f.username.clone()))
        .with_context(|| format!("you aren't friends with {wanted}"))
}

/// The id and username of a friend who shares their collection.
fn find_sharing(
    conn: &Connection,
    tokens: &TokenStore,
    username: &str,
    offline: bool,
) -> Result<(String, String)> {
    let snapshot = if offline {
        cached(conn)?
    } else {
        refresh(conn, tokens)?
    };
    let (id, name) = find_friend(&snapshot, username)?;
    let friend = snapshot.friends.iter().find(|f| f.id == id);
    if !friend.is_some_and(|f| f.shares_collection) {
        bail!("{name} doesn't share their collection");
    }
    Ok((id, name))
}

fn visibility_text(visibility: Visibility) -> &'static str {
    match visibility {
        Visibility::Private => "your collection and groups are private",
        Visibility::Friends => "your friends can see your collection and groups",
        Visibility::Unknown => "your collection's visibility is new to this version",
    }
}

fn print_snapshot(s: &Snapshot, offline: bool) {
    match &s.profile.username {
        Some(name) => println!("you are {name}"),
        None => println!("you have no username yet: `scrollrack friends username NAME` picks one"),
    }
    println!("{}", visibility_text(s.profile.collection_visibility));
    if offline {
        println!("as of {}", time(s.refreshed_at));
    }
    println!("\nfriends ({})", s.friends.len());
    for f in &s.friends {
        let collection = match (f.shares_collection, f.collection_synced_at) {
            (false, _) => "doesn't share their collection".to_string(),
            (true, Some(at)) => format!("shares {} cards (as of {})", f.copies, time(at)),
            (true, None) => "shares their collection (not fetched yet)".to_string(),
        };
        println!("  {:<20} {collection}", f.username);
    }
    for (title, list) in [
        ("requests to you", &s.incoming),
        ("requests you sent", &s.outgoing),
    ] {
        if !list.is_empty() {
            println!("\n{title} ({})", list.len());
            for r in list {
                println!("  {:<20} {}", r.username, time(r.created_at));
            }
        }
    }
    if !s.blocked.is_empty() {
        println!("\nblocked ({})", s.blocked.len());
        for b in &s.blocked {
            println!("  {}", b.username);
        }
    }
}
