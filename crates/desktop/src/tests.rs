//! The whole app in a headless window, against a server in memory: signing
//! in, syncing in the background, what remote changes do to the views, and
//! friends.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::base::ReduceMotionPreference;
use gpui_kit::component::input::InputState;
use gpui_kit::component::{ActiveTheme as _, WindowExt as _};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Bounds, Context, ElementId, Entity, Hsla, Modifiers,
    MouseButton, OperatingSystem, Pixels, PlatformInfo, PlatformInput, PlatformTarget, RenderImage,
    ScrollDelta, ScrollEvent, SharedString, TestAppContext, TouchPhase, VisualTestContext, Window,
    point, px, size,
};
use image::{Frame, Rgba, RgbaImage};
use rusqlite::Connection;
use scrollrack_core::bracket::Bracket;
use scrollrack_core::buildable;
use scrollrack_core::collection::{self, ListOptions, Slot};
use scrollrack_core::combos;
use scrollrack_core::deck_sites::{self, Having, Listing, SiteDeck};
use scrollrack_core::decks::{self, DeckUpdate};
use scrollrack_core::friends;
use scrollrack_core::groups::{self, Kind};
use scrollrack_core::model::{Board, Finish, Foiling, Marketplace};
use scrollrack_core::news::{self, Feed};
use scrollrack_core::prices::Files;
use scrollrack_core::refresh;
use scrollrack_core::sync::account::{self, CollectionChoice};
use scrollrack_core::sync::protocol::MAX_DECK_DESCRIPTION;
use scrollrack_core::sync::protocol::validate::normalize_username;
use scrollrack_core::sync::protocol::{
    Account, BlockedPerson, CollectionRow, Comment, CommentsPage, DeckCardRow, DeckCategoriesRow,
    DeckRow, DeckStats, Device, ErrorBody, ErrorCode, Export, Friend, FriendCollectionPage,
    FriendCollectionRequest, FriendRequest, GroupCardRow, GroupRow, NewComment, OwnDeckStats,
    Profile, ProfileUpdate, PublicDeck, PublicDeckSort, PublicDeckSummary, PublicDecksPage,
    PublicDecksRequest, RequestOutcome, SharedCollection, Social, SyncRequest, SyncResponse,
    VerifyResponse, Visibility,
};
use scrollrack_core::sync::testkit::{self, MemoryServer, card_id};
use scrollrack_core::sync::{self as core_sync, ApiError, Db as _, TokenStore, Transport};
use scrollrack_core::{catalog, db, settings};
use scrollrack_foil::Light;

use crate::app::{self, OpenUser, ScrollRackApp, Startup, Tab};
use crate::buildable_view::DeckSource;
use crate::catalog::Catalog;
use crate::deck_editor::{DeckEditor, EditorEvent};
use crate::dialogs::FetchDeck;
use crate::foil::Shine;
use crate::friends_view::FriendsView;
use crate::image_cache;
use crate::preferences::{self, Accent, Appearance, Preferences};
use crate::sync::{Config, Server};
use crate::updates;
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
    /// Likewise when asked for a code to sign in with.
    refuse_codes: Option<ErrorCode>,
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
    world: World,
    /// The feed of every news site; without one they can't be reached.
    news: Option<String>,
    /// The news sites asked, in order.
    news_asked: Vec<&'static str>,
}

/// The friends endpoints' side of the server: everyone else, and how they
/// stand with this account.
#[derive(Default)]
struct World {
    /// A server from before profiles had pictures.
    ignores_pictures: bool,
    /// Requests to the friends endpoints, in order: kept apart from `log`,
    /// as every sync is followed by one.
    log: Vec<String>,
    /// Answer friends requests with this.
    refuse: Option<ErrorCode>,
    profile: Profile,
    people: Vec<Person>,
    /// Account ids, and since when.
    friends: Vec<(String, i64)>,
    incoming: Vec<String>,
    outgoing: Vec<String>,
    blocked: Vec<String>,
    /// Public decks, this account's too, and what's written about them, newest
    /// first.
    decks: Vec<(PublicDeck, Vec<Comment>)>,
}

/// Public decks in a page of them, and comments: few, to need several.
const DECKS_PAGE: usize = 3;
const COMMENTS_PAGE: usize = 2;

/// Someone else with an account.
struct Person {
    id: String,
    username: String,
    visibility: Visibility,
    epoch: String,
    /// Their collection: each entry with the version of its last change.
    collection: Vec<(i64, CollectionRow)>,
    /// Their groups and what's in them, likewise.
    groups: Vec<(i64, GroupRow)>,
    group_cards: Vec<(i64, GroupCardRow)>,
    version: i64,
}

/// Rows in a page of a friend's collection: small, to need several.
const FRIEND_PAGE: usize = 2;

impl World {
    fn person(&self, id: &str) -> Option<&Person> {
        self.people.iter().find(|p| p.id == id)
    }

    fn named(&mut self, username: &str) -> &mut Person {
        (self.people.iter_mut())
            .find(|p| p.username == username)
            .unwrap_or_else(|| panic!("nobody is called {username}"))
    }

    /// A public deck, if this account may see it.
    fn deck(&mut self, owner: &str, id: &str) -> Result<&mut (PublicDeck, Vec<Comment>), ApiError> {
        let blocked = self.blocked.iter().any(|b| b == owner);
        (self.decks.iter_mut())
            .find(|(d, _)| d.owner.id == owner && d.deck.id == id && !blocked)
            .ok_or(refused(ErrorCode::NotFound))
    }

    fn is_friend(&self, id: &str) -> bool {
        self.friends.iter().any(|(f, _)| f == id)
    }

    fn requests(&self, ids: &[String]) -> Vec<FriendRequest> {
        let mut list: Vec<FriendRequest> = (ids.iter())
            .filter_map(|id| self.person(id))
            .map(|p| FriendRequest {
                id: p.id.clone(),
                username: p.username.clone(),
                created_at: 0,
            })
            .collect();
        list.sort_by(|a, b| a.username.cmp(&b.username));
        list
    }

    fn social(&self) -> Social {
        let mut friends: Vec<Friend> = (self.friends.iter())
            .filter_map(|(id, since)| {
                let p = self.person(id)?;
                Some(Friend {
                    id: p.id.clone(),
                    username: p.username.clone(),
                    since: *since,
                    collection: (p.visibility == Visibility::Friends).then(|| SharedCollection {
                        version: p.version,
                        epoch: p.epoch.clone(),
                    }),
                })
            })
            .collect();
        friends.sort_by(|a, b| a.username.cmp(&b.username));
        let mut blocked: Vec<BlockedPerson> = (self.blocked.iter())
            .filter_map(|id| self.person(id))
            .map(|p| BlockedPerson {
                id: p.id.clone(),
                username: p.username.clone(),
                created_at: 0,
            })
            .collect();
        blocked.sort_by(|a, b| a.username.cmp(&b.username));
        Social {
            profile: self.profile.clone(),
            friends,
            incoming: self.requests(&self.incoming),
            outgoing: self.requests(&self.outgoing),
            blocked,
            decks: (self.decks.iter())
                .filter(|(d, _)| d.owner.id == the_account().id)
                .map(|(d, _)| OwnDeckStats {
                    deck_id: d.deck.id.clone(),
                    stats: d.stats,
                })
                .collect(),
        }
    }
}

fn oracle_of(i: usize) -> String {
    format!("00000000-0000-4000-9000-{:012}", i / 2)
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

    /// Log a friends request; the world, unless it fails.
    fn social_request(
        &self,
        what: impl Into<String>,
    ) -> Result<std::sync::MutexGuard<'_, State>, ApiError> {
        let mut state = self.state.lock().unwrap();
        state.world.log.push(what.into());
        if state.offline {
            return Err(ApiError::Offline("no network".into()));
        }
        if let Some(code) = state.world.refuse {
            return Err(refused(code));
        }
        Ok(state)
    }

    /// The friends requests since the last call.
    fn take_social(&self) -> Vec<String> {
        std::mem::take(&mut self.state.lock().unwrap().world.log)
    }

    fn world(&self, change: impl FnOnce(&mut World)) {
        change(&mut self.state.lock().unwrap().world);
    }

    /// Someone else signs up; returns their account id.
    fn person(&self, username: &str) -> String {
        let mut state = self.state.lock().unwrap();
        let people = &mut state.world.people;
        let id = format!("33333333-3333-4333-8333-{:012}", people.len());
        people.push(Person {
            id: id.clone(),
            username: username.into(),
            visibility: Visibility::Private,
            epoch: "e1".into(),
            collection: Vec::new(),
            groups: Vec::new(),
            group_cards: Vec::new(),
            version: 0,
        });
        id
    }

    /// They become my friend.
    fn befriend(&self, username: &str) -> String {
        let id = self.person(username);
        self.world(|w| w.friends.push((id.clone(), 0)));
        id
    }

    /// They let friends see their collection, which is `cards` (catalog
    /// index, copies), nonfoil and near mint.
    fn shares(&self, username: &str, cards: &[(usize, i64)]) {
        self.world(|w| {
            let person = w.named(username);
            person.visibility = Visibility::Friends;
            for &(i, quantity) in cards {
                person.version += 1;
                let version = person.version;
                person.collection.retain(|(_, r)| r.card_id != card_id(i));
                person.collection.push((
                    version,
                    CollectionRow {
                        card_id: card_id(i),
                        finish: "nonfoil".into(),
                        condition: "nm".into(),
                        lang: "en".into(),
                        oracle_id: oracle_of(i),
                        quantity,
                        updated_at: 0,
                    },
                ));
            }
        });
    }
}

impl Fake {
    /// They have the group `name` (also its id), with `cards` in it, as in
    /// [`Self::shares`]; or no longer, without any.
    fn has_group(&self, username: &str, name: &str, kind: Kind, cards: Option<&[(usize, i64)]>) {
        self.world(|w| {
            let person = w.named(username);
            person.version += 1;
            person.groups.retain(|(_, g)| g.id != name);
            person.group_cards.retain(|(_, c)| c.group_id != name);
            person.groups.push((
                person.version,
                GroupRow {
                    id: name.into(),
                    name: name.into(),
                    kind: kind.as_str().into(),
                    deleted: cards.is_none(),
                    created_at: 0,
                    updated_at: 0,
                },
            ));
            for &(i, quantity) in cards.unwrap_or_default() {
                person.version += 1;
                person.group_cards.push((
                    person.version,
                    GroupCardRow {
                        group_id: name.into(),
                        card_id: card_id(i),
                        finish: "nonfoil".into(),
                        condition: "nm".into(),
                        lang: "en".into(),
                        oracle_id: oracle_of(i),
                        quantity,
                        updated_at: 0,
                    },
                ));
            }
        });
    }
}

impl Fake {
    /// They made the deck `name` (also its id) public, with `cards` in it (catalog
    /// index, copies). Without a person called `username`, it's this account's.
    fn publishes(&self, username: &str, name: &str, cards: &[(usize, i64)], stats: DeckStats) {
        self.world(|w| {
            let owner = (w.people.iter())
                .find(|p| p.username == username)
                .map_or(the_account().id, |p| p.id.clone());
            let row = |&(i, quantity): &(usize, i64)| DeckCardRow {
                deck_id: name.into(),
                board: "main".into(),
                card_id: card_id(i),
                finish: "nonfoil".into(),
                oracle_id: oracle_of(i),
                quantity,
                updated_at: 0,
            };
            let deck = PublicDeck {
                owner: scrollrack_core::sync::protocol::Person {
                    id: owner,
                    username: username.into(),
                },
                deck: DeckRow {
                    id: name.into(),
                    name: name.into(),
                    format: Some("modern".into()),
                    description: "Attack.".into(),
                    banner_card_id: None,
                    banner_position: None,
                    bracket: None,
                    public: true,
                    deleted: false,
                    created_at: 0,
                    updated_at: 0,
                },
                cards: cards.iter().map(row).collect(),
                categories: Vec::new(),
                stats,
                liked: false,
            };
            w.decks.push((deck, Vec::new()));
        });
    }

    /// `username` writes about the deck `name`.
    fn comments(&self, username: &str, name: &str, text: &str) {
        self.world(|w| {
            let author = scrollrack_core::sync::protocol::Person {
                id: w.named(username).id.clone(),
                username: username.into(),
            };
            let (deck, comments) = (w.decks.iter_mut())
                .find(|(d, _)| d.deck.name == name)
                .unwrap();
            deck.stats.comments += 1;
            comments.insert(
                0,
                Comment {
                    id: format!("c-{text}"),
                    author,
                    text: text.into(),
                    created_at: 0,
                },
            );
        });
    }
}

/// The rows with a version in `page`, in order.
fn rows_in<T: Clone>(rows: &[(i64, T)], page: &std::ops::RangeInclusive<i64>) -> Vec<T> {
    let mut rows: Vec<_> = rows.iter().filter(|(v, _)| page.contains(v)).collect();
    rows.sort_by_key(|(v, _)| *v);
    rows.into_iter().map(|(_, r)| r.clone()).collect()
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
        self.fake.request(format!("code {email}"))?;
        match self.fake.state.lock().unwrap().refuse_codes {
            Some(code) => Err(refused(code)),
            None => Ok(()),
        }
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
            deck_categories: Vec::new(),
            collection: Vec::new(),
            groups: Vec::new(),
            group_cards: Vec::new(),
            social: Default::default(),
            comments: Vec::new(),
            likes: Vec::new(),
        })
    }

    fn social(&self) -> Result<Social, ApiError> {
        Ok(self.fake.social_request("social")?.world.social())
    }

    fn update_profile(&self, update: &ProfileUpdate) -> Result<Profile, ApiError> {
        let mut state = self.fake.social_request("profile")?;
        let world = &mut state.world;
        if let Some(name) = &update.username {
            let name = normalize_username(name).ok_or(refused(ErrorCode::InvalidUsername))?;
            if world.people.iter().any(|p| p.username == name) {
                return Err(refused(ErrorCode::UsernameTaken));
            }
            world.profile.username = Some(name);
        }
        if let Some(visibility) = update.collection_visibility {
            world.profile.collection_visibility = visibility;
        }
        if !world.ignores_pictures {
            if let Some(card_id) = &update.avatar_card_id {
                world.profile.avatar_card_id = card_id.clone();
            }
            if let Some(card_id) = &update.banner_card_id {
                world.profile.banner_card_id = card_id.clone();
            }
        }
        Ok(world.profile.clone())
    }

    fn send_friend_request(&self, username: &str) -> Result<RequestOutcome, ApiError> {
        let mut state = self.fake.social_request(format!("request {username}"))?;
        let world = &mut state.world;
        if world.profile.username.is_none() {
            return Err(refused(ErrorCode::UsernameRequired));
        }
        let name = normalize_username(username).ok_or(refused(ErrorCode::InvalidUsername))?;
        let id = (world.people.iter())
            .find(|p| p.username == name)
            .map(|p| p.id.clone())
            .ok_or(refused(ErrorCode::NotFound))?;
        if world.blocked.contains(&id) {
            return Err(refused(ErrorCode::Blocked));
        }
        if world.is_friend(&id) {
            return Ok(RequestOutcome::AlreadyFriends);
        }
        if world.incoming.contains(&id) {
            world.incoming.retain(|i| *i != id);
            world.friends.push((id, 0));
            return Ok(RequestOutcome::Friends);
        }
        if !world.outgoing.contains(&id) {
            world.outgoing.push(id);
        }
        Ok(RequestOutcome::Sent)
    }

    fn accept_friend_request(&self, id: &str) -> Result<(), ApiError> {
        let mut state = self.fake.social_request(format!("accept {id}"))?;
        let world = &mut state.world;
        if !world.incoming.iter().any(|i| i == id) {
            return Err(refused(ErrorCode::NotFound));
        }
        world.incoming.retain(|i| i != id);
        world.friends.push((id.to_string(), 0));
        Ok(())
    }

    fn delete_friend_request(&self, id: &str) -> Result<(), ApiError> {
        let mut state = self.fake.social_request(format!("delete request {id}"))?;
        state.world.incoming.retain(|i| i != id);
        state.world.outgoing.retain(|i| i != id);
        Ok(())
    }

    fn remove_friend(&self, id: &str) -> Result<(), ApiError> {
        let mut state = self.fake.social_request(format!("unfriend {id}"))?;
        state.world.friends.retain(|(f, _)| f != id);
        Ok(())
    }

    fn block(&self, id: &str) -> Result<(), ApiError> {
        let mut state = self.fake.social_request(format!("block {id}"))?;
        let world = &mut state.world;
        world.friends.retain(|(f, _)| f != id);
        world.incoming.retain(|i| i != id);
        world.outgoing.retain(|i| i != id);
        if !world.blocked.iter().any(|b| b == id) {
            world.blocked.push(id.to_string());
        }
        Ok(())
    }

    fn unblock(&self, id: &str) -> Result<(), ApiError> {
        let mut state = self.fake.social_request(format!("unblock {id}"))?;
        state.world.blocked.retain(|b| b != id);
        Ok(())
    }

    fn friend_collection(
        &self,
        id: &str,
        request: &FriendCollectionRequest,
    ) -> Result<FriendCollectionPage, ApiError> {
        let state = self.fake.social_request(format!("collection {id}"))?;
        let world = &state.world;
        let person = (world.person(id))
            .filter(|p| world.is_friend(id) && p.visibility == Visibility::Friends)
            .ok_or(refused(ErrorCode::NotFound))?;
        if request.epoch.as_ref().is_some_and(|e| *e != person.epoch)
            || request.cursor > person.version
        {
            return Err(refused(ErrorCode::Resync));
        }
        let mut versions: Vec<i64> = (person.collection.iter().map(|r| r.0))
            .chain(person.groups.iter().map(|r| r.0))
            .chain(person.group_cards.iter().map(|r| r.0))
            .filter(|v| *v > request.cursor)
            .collect();
        versions.sort_unstable();
        let more = versions.len() > FRIEND_PAGE;
        versions.truncate(FRIEND_PAGE);
        let cursor = versions.last().copied().unwrap_or(request.cursor);
        let page = request.cursor + 1..=cursor;
        Ok(FriendCollectionPage {
            cursor,
            more,
            epoch: person.epoch.clone(),
            collection: rows_in(&person.collection, &page),
            groups: rows_in(&person.groups, &page),
            group_cards: rows_in(&person.group_cards, &page),
        })
    }

    fn public_decks(&self, request: &PublicDecksRequest) -> Result<PublicDecksPage, ApiError> {
        let mut what = format!("decks {}", request.offset);
        if request.friends {
            what += " of friends";
        }
        if !request.search.is_empty() {
            what += &format!(" like {}", request.search);
        }
        let state = self.fake.social_request(what)?;
        let world = &state.world;
        let mut decks: Vec<&PublicDeck> = (world.decks.iter().map(|(d, _)| d))
            .filter(|d| !world.blocked.contains(&d.owner.id))
            .filter(|d| !request.friends || world.is_friend(&d.owner.id))
            .filter(|d| {
                d.deck.name.contains(&request.search) || d.owner.username.contains(&request.search)
            })
            .collect();
        match request.sort {
            PublicDeckSort::Newest => decks.reverse(),
            PublicDeckSort::Likes => decks.sort_by_key(|d| std::cmp::Reverse(d.stats.likes)),
            PublicDeckSort::Views => decks.sort_by_key(|d| std::cmp::Reverse(d.stats.views)),
        }
        let rest = decks.split_off(decks.len().min(request.offset as usize));
        Ok(PublicDecksPage {
            more: rest.len() > DECKS_PAGE,
            decks: (rest.into_iter().take(DECKS_PAGE))
                .map(|d| PublicDeckSummary {
                    owner: d.owner.clone(),
                    id: d.deck.id.clone(),
                    name: d.deck.name.clone(),
                    format: d.deck.format.clone(),
                    cover_card_id: d.cards.first().map(|c| c.card_id.clone()),
                    cards: d.cards.iter().map(|c| c.quantity as u64).sum(),
                    published_at: 0,
                    stats: d.stats,
                })
                .collect(),
        })
    }

    fn public_deck(&self, owner: &str, deck: &str) -> Result<PublicDeck, ApiError> {
        let mut state = self.fake.social_request(format!("deck {deck}"))?;
        let (deck, _) = state.world.deck(owner, deck)?;
        deck.stats.views += 1;
        Ok(deck.clone())
    }

    fn like_deck(&self, owner: &str, deck: &str, like: bool) -> Result<DeckStats, ApiError> {
        let what = if like { "like" } else { "unlike" };
        let mut state = self.fake.social_request(format!("{what} {deck}"))?;
        let (deck, _) = state.world.deck(owner, deck)?;
        if deck.liked != like {
            deck.liked = like;
            deck.stats.likes = match like {
                true => deck.stats.likes + 1,
                false => deck.stats.likes - 1,
            };
        }
        Ok(deck.stats)
    }

    fn deck_comments(
        &self,
        owner: &str,
        deck: &str,
        before: Option<i64>,
    ) -> Result<CommentsPage, ApiError> {
        let mut state = self.fake.social_request(format!("comments {deck}"))?;
        let blocked = state.world.blocked.clone();
        let (_, comments) = state.world.deck(owner, deck)?;
        // How many were written before it, and it.
        let last = before.map_or(comments.len(), |b| b as usize - 1);
        let from = comments.len() - last;
        let left = last.saturating_sub(COMMENTS_PAGE);
        Ok(CommentsPage {
            comments: (comments[from..].iter().take(COMMENTS_PAGE))
                .filter(|c| !blocked.contains(&c.author.id))
                .cloned()
                .collect(),
            before: (left > 0).then_some(left as i64 + 1),
        })
    }

    fn add_deck_comment(
        &self,
        owner: &str,
        deck: &str,
        comment: &NewComment,
    ) -> Result<Comment, ApiError> {
        let mut state = self
            .fake
            .social_request(format!("write {}", comment.text))?;
        let username =
            (state.world.profile.username.clone()).ok_or(refused(ErrorCode::UsernameRequired))?;
        let (deck, comments) = state.world.deck(owner, deck)?;
        let comment = Comment {
            id: comment.id.clone(),
            author: scrollrack_core::sync::protocol::Person {
                id: the_account().id,
                username,
            },
            text: comment.text.clone(),
            created_at: 0,
        };
        comments.insert(0, comment.clone());
        deck.stats.comments += 1;
        Ok(comment)
    }

    fn delete_deck_comment(&self, owner: &str, deck: &str, comment: &str) -> Result<(), ApiError> {
        let mut state = self.fake.social_request("delete comment")?;
        let (deck, comments) = state.world.deck(owner, deck)?;
        comments.retain(|c| c.id != comment);
        deck.stats.comments = comments.len() as u64;
        Ok(())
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

/// What `scrollrack account login` with another account does.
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
    app: Entity<ScrollRackApp>,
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
    /// The account has no username, otherwise it's "myname".
    no_username: bool,
    /// Runs on the database before the app opens it.
    data: Option<fn(&Connection)>,
    /// Likewise on the catalog.
    catalog: Option<fn(&Connection)>,
    /// Sets up the server's friends before the app opens.
    world: Option<fn(&Fake)>,
    /// Fetch friends into the database before the app opens: what an earlier
    /// run left.
    cached_friends: bool,
    /// The server can't be reached from the start.
    offline: bool,
    /// Open on the tab from the settings, not on Decks.
    start: bool,
    /// Keep the card data up to date from here. The databases are files then.
    cards: Option<Arc<NewCards>>,
    /// Start without a catalog that can be opened: makes what's there instead.
    /// The user's database is one of its own then, not [`Ui::user`].
    no_catalog: Option<fn(&Path)>,
    /// Update the app from here.
    updates: Option<Arc<Releases>>,
    /// The user's database can't be opened.
    broken_user: bool,
}

fn nameless() -> Setup {
    Setup {
        no_username: true,
        ..Setup::default()
    }
}

fn open(cx: &mut TestAppContext, setup: Setup) -> Ui<'_> {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "scrollrack-desktop-{}-{}",
        std::process::id(),
        COUNT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let tokens = TokenStore::Files(dir.clone());
    let fake = Arc::new(Fake::default());
    fake.world(|w| w.profile.username = (!setup.no_username).then(|| "myname".into()));

    let files =
        (setup.cards.is_some()).then(|| (dir.join("catalog.sqlite"), dir.join("user.sqlite")));
    let conn = match &files {
        Some((catalog, _)) if let Some(make) = setup.no_catalog => {
            make(catalog);
            testkit::device()
        }
        Some((catalog, user)) => {
            testkit::add_test_cards(&db::open(catalog).unwrap());
            db::open_user(user, catalog).unwrap()
        }
        None => testkit::device(),
    };
    if setup.signed_in {
        testkit::link_device(&conn, &the_account());
        tokens.save("key", "token-0").unwrap();
    }
    if let Some(data) = setup.data {
        data(&conn);
    }
    if let Some(world) = setup.world {
        world(&fake);
    }
    if setup.cached_friends {
        let identity = account::current(&conn).unwrap().unwrap().identity();
        let server: &dyn Server = &Connected {
            fake: fake.clone(),
            token: Some("token-0".into()),
        };
        friends::refresh(&conn, &server, &identity).unwrap();
        fake.take_social();
    }
    fake.set(|s| s.offline = setup.offline);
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
    let conn = testkit::device();
    if let Some(catalog) = setup.catalog {
        catalog(&conn);
    }
    let catalog = match &files {
        Some((catalog, _)) => Catalog::open(catalog),
        None => Ok(Catalog::from_connection(conn)),
    };
    assert_eq!(catalog.is_err(), setup.no_catalog.is_some());
    let open_user: OpenUser = match &files {
        Some((catalog, path)) if setup.no_catalog.is_some() => {
            let (catalog, path) = (catalog.clone(), path.clone());
            Box::new(move || Ok((UserData::open(&path, &catalog)?, config)))
        }
        _ if setup.broken_user => Box::new(|| Err("it's broken".into())),
        _ => {
            let user = user.clone();
            Box::new(move || Ok((user, config)))
        }
    };
    let news = Feed::with_fetch(dir.join("news.json"), {
        let fake = fake.clone();
        move |source| {
            let mut state = fake.state.lock().unwrap();
            state.news_asked.push(source.name);
            state.news.clone().ok_or(news::Error::NoStories)
        }
    });
    cx.update(|cx| {
        gpui_kit::init(cx);
        image_cache::init(cx);
        user_data::init(cx);
        app::bind_keys(cx);
        // Dialogs close at once.
        cx.set_reduce_motion(true);
        if let (Some((path, _)), Some(source)) = (files, setup.cards) {
            crate::card_data::init(source, path, catalog.as_ref().ok().cloned(), cx);
        }
        if let Some(source) = setup.updates {
            updates::init(source, cx);
        }
    });
    let opening = cx.update(|cx| {
        gpui_kit::open_window(app::window_options(), cx, move |window, cx| {
            let startup = Startup {
                tab: (!setup.start).then_some(Tab::Decks),
                ..Startup::default()
            };
            cx.new(|cx| ScrollRackApp::new(catalog, open_user, news, startup, window, cx))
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

    fn has_id(&mut self, id: impl Into<ElementId>) -> bool {
        let id = id.into();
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

    /// How many notifications show. Their text isn't [`Self::text`].
    fn notifications(&mut self) -> usize {
        self.window
            .update(self.cx, |_, window, cx| window.notifications(cx).len())
            .unwrap()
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

    fn click_id(&mut self, id: impl Into<ElementId>) {
        let id = id.into();
        self.window
            .update(self.cx, |_, window, cx| window.click(id, cx))
            .unwrap();
        self.frame();
    }

    /// Open the Friends tab with the switcher.
    fn friends_tab(&mut self) {
        self.click_id(("tabs", 4usize));
    }

    fn friends_view(&mut self) -> Entity<FriendsView> {
        let app = self.app.clone();
        self.cx.update(|cx| app.read(cx).friends_view())
    }

    /// Type `text` into the box `which` of the Friends tab, and press enter.
    fn type_into(&mut self, which: fn(&FriendsView) -> Entity<InputState>, text: &str) {
        let view = self.friends_view();
        self.window
            .update(self.cx, |_, window, cx| {
                let input = which(view.read(cx));
                input.update(cx, |i, cx| {
                    i.set_value("", window, cx);
                    i.focus(window, cx);
                });
            })
            .unwrap();
        self.frame();
        self.input(text);
        self.press("enter");
    }

    /// The cards listed in the open friend's collection, if it's shown.
    fn friend_cards(&mut self) -> Option<Vec<String>> {
        self.frame();
        let view = self.friends_view();
        self.cx
            .update(|cx| Some(view.read(cx).collection()?.read(cx).names()))
    }

    fn open_card(&mut self, id: &str) {
        let (app, id) = (self.app.clone(), id.to_string());
        self.window
            .update(self.cx, |_, window, cx| {
                app.update(cx, |app, cx| app.open_card(&id, None, None, window, cx))
            })
            .unwrap();
        self.frame();
    }

    /// The finish picked for the price of the open card.
    fn finish(&mut self) -> Finish {
        self.frame();
        let app = self.app.clone();
        self.cx.update(|cx| {
            let card = app.read(cx).detail().unwrap();
            card.read(cx).finish()
        })
    }

    /// The card that's open, if there's one.
    fn card(&mut self) -> Option<String> {
        self.frame();
        let app = self.app.clone();
        self.cx.update(|cx| {
            let detail = app.read(cx).detail()?;
            detail.read(cx).shown().map(str::to_string)
        })
    }

    /// The friends the open card says have it.
    fn owners(&mut self) -> Vec<(String, u32)> {
        self.frame();
        let app = self.app.clone();
        self.cx
            .update(|cx| app.read(cx).detail().unwrap().read(cx).owners())
    }

    /// Open sign-in, or account settings through the profile.
    fn open_account(&mut self) {
        self.click("account");
        if self.has("profile-account") {
            self.click("profile-account");
        }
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
    ui.open_account();
    ui.sees("Email address");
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
    ui.open_account();
    ui.click("account-sign-out");
    assert!(!ui.has("account-send-code"), "no server to sign back in to");
    assert!(ui.has("settings-button"));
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
    ui.open_account();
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
    assert!(!ui.has("account-send-code"), "no sign-in page by itself");
    ui.edit(two_cards);
    ui.leave_and_come_back();
    ui.wait(2000.);
    assert_eq!(ui.fake.take(), [""; 0]);
    ui.open_account();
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
    // `scrollrack account login`, then the first sync merges the account's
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
    ui.open_account();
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
    ui.open_account();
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
    ui.open_account();
    ui.sees("too old to sync. Please update it.");
    ui.fake.take();
    ui.click("account-sync");
    assert_eq!(ui.fake.take(), ["sync"]);
    assert!(ui.signed_in());
}

// ---------------------------------------------------------------------------
// Sign-in and account settings

#[gpui_kit::test]
fn signing_in_replaces_the_window_until_dismissed(cx: &mut TestAppContext) {
    let mut ui = open(cx, Setup::default());
    ui.resize(app::MIN_WINDOW_WIDTH, 480.);
    ui.cx.update(|cx| cx.set_reduce_motion(false));
    ui.open_account();
    ui.sees("Email address");
    assert!(!ui.has("dialog"));
    assert!(!ui.has("settings-button"));
    assert!(ui.bounds("account-cancel").bottom() <= px(480.));

    ui.input(EMAIL);
    ui.click("account-cancel");
    assert_eq!(ui.tab(), Tab::Decks);
    assert!(ui.has("settings-button"));
    ui.open_account();
    // A fresh form does not retain the last address.
    ui.press("enter");
    assert_eq!(ui.fake.take(), [""; 0]);
    ui.press("escape");
    ui.press("secondary-2");
    assert_eq!(ui.tab(), Tab::Search);
}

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
    ui.fake
        .world(|w| w.profile.username = Some("myname".into()));
    ui.open_account();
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

    ui.press("secondary-a");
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
    ui.sees("Email address");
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
    ui.fake
        .world(|w| w.profile.username = Some("myname".into()));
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
fn a_new_account_is_asked_for_a_username(cx: &mut TestAppContext) {
    let mut ui = open(cx, nameless());
    ui.fake.person("taken");
    ui.resize(app::MIN_WINDOW_WIDTH, 480.);
    ui.enter_code();
    ui.sees("Pick a username");
    assert!(ui.bounds("account-leave").bottom() <= px(480.));
    assert!(ui.signed_in());
    assert!(!ui.has("settings-button"), "before anything else");
    ui.wait(10.);
    ui.fake.take_social();

    // It has the focus.
    ui.press("enter");
    ui.input("no way!");
    ui.press("enter");
    ui.sees("Usernames are 3 to 20 letters, digits or _, starting with a letter");
    assert_eq!(ui.fake.take_social(), [""; 0], "checked here first");
    ui.press("secondary-a");
    ui.input("taken");
    ui.press("enter");
    ui.sees("That username is taken");
    ui.press("secondary-a");
    ui.input(" Alex_1 ");
    ui.click("account-username");
    assert_eq!(ui.fake.take_social(), ["profile", "profile", "social"]);
    ui.sees_no("Pick a username");
    ui.sees(EMAIL);
    ui.press("escape");
    ui.friends_tab();
    ui.sees("alex_1");
    ui.sees_no("Choose a username");
}

#[gpui_kit::test]
fn an_account_has_to_have_a_username(cx: &mut TestAppContext) {
    let mut ui = open(cx, nameless());
    ui.enter_code();
    ui.sees("Pick a username");
    ui.press("escape");
    ui.sees("Pick a username");
    assert!(!ui.has("account-cancel"));
    // Without the server, the way out.
    ui.fake.set(|s| s.offline = true);
    ui.input("alex_1");
    ui.press("enter");
    ui.sees("Can't reach the server");
    ui.click("account-leave");
    assert!(!ui.signed_in());
    ui.sees_no("Pick a username");
    assert!(ui.has("settings-button"));
    ui.wait(1000.);
    ui.sees_no("Pick a username");
}

#[gpui_kit::test]
fn a_username_is_asked_for_at_the_start(cx: &mut TestAppContext) {
    let setup = Setup {
        signed_in: true,
        ..nameless()
    };
    let mut ui = open(cx, setup);
    ui.sees("Pick a username");
    ui.input("alex_1");
    ui.press("enter");
    ui.sees_no("Pick a username");
    assert!(ui.has("settings-button") && !ui.has("dialog"));
    ui.wait(200.);
    ui.sees_no("Pick a username");
}

#[gpui_kit::test]
fn a_username_from_another_device_will_do(cx: &mut TestAppContext) {
    let setup = Setup {
        signed_in: true,
        ..nameless()
    };
    let mut ui = open(cx, setup);
    ui.sees("Pick a username");
    ui.fake
        .world(|w| w.profile.username = Some("myname".into()));
    ui.wait(60.);
    ui.sees_no("Pick a username");
}

/// Signed in without a username, which isn't confirmed yet: the server could
/// only be reached after the start.
fn unconfirmed(cx: &mut TestAppContext, data: Option<fn(&Connection)>) -> Ui<'_> {
    let setup = Setup {
        signed_in: true,
        cached_friends: true,
        offline: true,
        data,
        ..nameless()
    };
    let ui = open(cx, setup);
    ui.fake.set(|s| s.offline = false);
    ui
}

#[gpui_kit::test]
fn a_missing_username_is_confirmed_first(cx: &mut TestAppContext) {
    let mut ui = unconfirmed(cx, None);
    ui.wait(1.);
    ui.sees_no("Pick a username");
    ui.wait(60.);
    ui.sees("Pick a username");
}

#[gpui_kit::test]
fn a_username_that_cannot_be_read_is_not_missing(cx: &mut TestAppContext) {
    // What a refresh stores can't be read back.
    let unreadable = |conn: &Connection| {
        conn.execute_batch(
            "CREATE TRIGGER unreadable AFTER INSERT ON social_profile BEGIN
                 UPDATE social_profile SET refreshed_at = 'never';
             END",
        )
        .unwrap();
    };
    let mut ui = unconfirmed(cx, None);
    ui.db(unreadable);
    ui.fake
        .world(|w| w.profile.username = Some("myname".into()));
    ui.wait(60.);
    let stored = "SELECT username FROM social_profile";
    let stored: Option<String> = ui.db(|c| c.query_row(stored, [], |r| r.get(0)).unwrap());
    assert_eq!(stored.as_deref(), Some("myname"), "it was refreshed");
    ui.sees_no("Pick a username");
}

#[gpui_kit::test]
fn a_username_waits_for_what_is_being_done(cx: &mut TestAppContext) {
    let setup = Setup {
        signed_in: true,
        offline: true,
        ..nameless()
    };
    let mut ui = open(cx, setup);
    ui.fake.set(|s| s.offline = false);
    ui.click("new-deck");
    ui.wait(60.);
    ui.sees_no("Pick a username");
    ui.press("escape");
    ui.wait(60.);
    ui.sees("Pick a username");
}

#[gpui_kit::test]
fn signing_in_works_without_knowing_the_username(cx: &mut TestAppContext) {
    let mut ui = open(cx, nameless());
    ui.fake.world(|w| w.refuse = Some(ErrorCode::Internal));
    ui.enter_code();
    assert!(ui.signed_in());
    ui.sees_no("Pick a username");
    ui.sees(EMAIL);
    ui.press("escape");
    ui.fake.world(|w| w.refuse = None);
    ui.wait(60.);
    ui.sees("Pick a username");
}

#[gpui_kit::test]
fn signed_out_while_choosing_a_username(cx: &mut TestAppContext) {
    let mut ui = open(cx, nameless());
    ui.enter_code();
    ui.sees("Pick a username");
    ui.fake.world(|w| w.refuse = Some(ErrorCode::Unauthorized));
    ui.input("alex_1");
    ui.press("enter");
    assert!(!ui.signed_in());
    ui.sees_no("Pick a username");
    assert!(ui.has("settings-button"));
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
    ui.open_account();
    ui.input(EMAIL);
    ui.click("account-send-code");
    ui.input(CODE);
    ui.fake.take();
    // Leave after the server has answered but before the page hears back.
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
    ui.open_account();
    ui.input(EMAIL);
    ui.press("enter");
    ui.sees("Can't reach the server");
    ui.fake.set(|s| s.offline = false);
    ui.press("enter");
    ui.sees("Enter the 6-digit code");
    ui.click("account-change-email");
    ui.sees("Email address");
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
    ui.open_account();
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
        decks::add_card(c, &deck.id, &decks::Slot::new(Board::Main, card_id(0)), 2).unwrap();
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
    other.edit(|c| {
        decks::add_card(c, &deck, &decks::Slot::new(Board::Main, card_id(2)), 1).unwrap()
    });
    ui.wait(62.);
    assert_eq!(ui.deck(), Some(("Burn".into(), 3)));
    ui.input(" B");
    let app = ui.app.clone();
    let typed = ui.cx.update(|cx| {
        let search = app.read(cx).editor().unwrap().read(cx).search_box();
        search.read(cx).value()
    });
    assert_eq!(typed, "Card B");

    // In the deck's name.
    ui.click("deck-title");
    ui.input("Bu");
    other.edit(|c| rename(c, &deck, "Burn 2"));
    other.edit(|c| {
        decks::add_card(c, &deck, &decks::Slot::new(Board::Main, card_id(2)), 1).unwrap()
    });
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
fn a_deck_is_renamed_where_its_name_is(cx: &mut TestAppContext) {
    let (mut ui, other, _) = with_deck(cx);
    let name = |ui: &mut Ui| ui.deck().unwrap().0;
    let header = |ui: &mut Ui| ui.bounds("deck-back").center().y;
    let (title, middle) = (ui.bounds("deck-title"), header(&mut ui));

    // The whole name is selected, and nothing moves.
    ui.click("deck-title");
    let edit = ui.bounds("deck-rename");
    assert_eq!(edit.origin.x + px(6.), title.origin.x);
    assert!(
        (edit.center().y - title.center().y).abs() < px(1.),
        "{title:?} to {edit:?}"
    );
    assert!((header(&mut ui) - middle).abs() < px(1.));
    ui.input("  Sligh ");
    ui.press("enter");
    assert!(!ui.has("deck-rename"));
    assert_eq!(name(&mut ui), "Sligh");

    // Escape leaves it as it was.
    ui.click("deck-title");
    ui.input("Oops");
    ui.press("escape");
    assert!(!ui.has("deck-rename"));
    assert_eq!(name(&mut ui), "Sligh");

    // So does a name that's empty.
    ui.click("deck-title");
    ui.press("backspace");
    ui.press("enter");
    assert!(!ui.has("deck-rename"));
    assert_eq!(name(&mut ui), "Sligh");

    // Clicking elsewhere saves it, from the menu too.
    ui.pick("deck-more", 1);
    ui.input("Red Deck Wins");
    assert_eq!(name(&mut ui), "Sligh");
    ui.click_id(("deck-pane", 1usize));
    assert!(!ui.has("deck-rename"));
    assert_eq!(name(&mut ui), "Red Deck Wins");

    // And so does leaving the deck, without a click.
    ui.click("deck-title");
    ui.input("Goblins");
    ui.press("secondary-3");
    assert_eq!(ui.decks(), ["Goblins"]);
    ui.wait(4.);
    other.sync();
    let there = decks::list_decks(&other.conn).unwrap();
    assert_eq!(there[0].deck.name, "Goblins");
    assert_eq!(ui.notifications(), 0);
}

#[gpui_kit::test]
fn a_deck_is_renamed_on_its_tile(cx: &mut TestAppContext) {
    let (mut ui, _, deck) = with_deck(cx);
    ui.click("deck-back");
    let (menu, tile) = (format!("deck-menu-{deck}"), format!("deck-name-{deck}"));
    let height = ui.bounds(SharedString::from(tile.clone())).size.height;

    // The second in the menu.
    ui.pick(&menu, 2);
    assert!(ui.has("deck-rename"));
    let editing = ui.bounds(SharedString::from(tile.clone())).size.height;
    assert!((editing - height).abs() < px(1.), "{height} to {editing}");
    ui.input("Sligh");
    // This doesn't open the deck.
    ui.click("deck-rename");
    assert!(ui.has("deck-rename"));
    ui.press("enter");
    assert!(!ui.has("deck-rename"));
    assert_eq!(ui.decks(), ["Sligh"]);

    ui.pick(&menu, 2);
    ui.input("Oops");
    ui.press("escape");
    assert!(!ui.has("deck-rename"));
    assert_eq!(ui.decks(), ["Sligh"]);

    // Another tab saves it; another app doesn't, yet.
    ui.leave_and_come_back();
    ui.pick(&menu, 2);
    ui.input("Goblins");
    ui.leave_and_come_back();
    assert!(ui.has("deck-rename"));
    assert_eq!(ui.decks(), ["Sligh"]);
    ui.press("secondary-1");
    ui.press("secondary-3");
    assert!(!ui.has("deck-rename"));
    assert_eq!(ui.decks(), ["Goblins"]);
}

#[gpui_kit::test]
fn buttons_change_what_is_there_now(cx: &mut TestAppContext) {
    let (mut ui, other, deck) = with_deck(cx);
    other.edit(|c| {
        decks::add_card(c, &deck, &decks::Slot::new(Board::Main, card_id(0)), 2).unwrap()
    });
    // It came in, but this click is on what was drawn before.
    ui.db(|c| core_sync::sync(c, &ui.fake.memory).unwrap());
    ui.click(&format!("inc-main-{}", card_id(0)));
    assert_eq!(ui.deck(), Some(("Burn".into(), 5)));
}

impl Ui<'_> {
    fn bounds(&mut self, id: impl Into<ElementId>) -> Bounds<Pixels> {
        let id = id.into();
        self.window
            .update(self.cx, |_, window, _| window.find(id).bounds())
            .unwrap()
    }

    fn hover(&mut self, id: &str) {
        let id = SharedString::from(id.to_string());
        self.window
            .update(self.cx, |_, window, cx| window.hover(id, cx))
            .unwrap();
        self.frame();
    }
}

#[gpui_kit::test]
fn hovering_a_row_shows_its_card(cx: &mut TestAppContext) {
    let (mut ui, _, deck) = with_deck(cx);
    ui.edit(|c| {
        decks::add_card(c, &deck, &decks::Slot::new(Board::Main, card_id(2)), 1).unwrap();
        decks::add_card(c, &deck, &decks::Slot::new(Board::Sideboard, card_id(0)), 1).unwrap();
    });
    let rows = [("main", 0), ("main", 2), ("side", 0)]
        .map(|(board, card)| format!("row-{board}-{}", card_id(card)));
    ui.frame();
    assert!(!ui.has("card-preview"));
    for (width, height) in [(app::MIN_WINDOW_WIDTH, 480.), (1280., 860.)] {
        ui.resize(width, height);
        for id in &rows {
            ui.hover(id);
            let row = ui.bounds(SharedString::from(id.clone()));
            let preview = ui.bounds("card-preview");
            let menu = ui.bounds(SharedString::from(id.replacen("row", "menu", 1)));
            // After the name, or beside the row without room for that.
            assert!(
                preview.right() <= menu.left() || preview.left() >= row.right(),
                "{row:?} {preview:?}"
            );
            assert!(preview.right() <= px(width), "{preview:?}");
            assert!(
                preview.top() >= px(0.) && preview.bottom() <= px(height),
                "{preview:?}"
            );
        }
    }
    ui.hover("deck-back");
    assert!(!ui.has("card-preview"));

    // The rows move from under the pointer.
    ui.hover(&rows[0]);
    assert!(ui.has("card-preview"));
    ui.window
        .update(ui.cx, |_, window, cx| {
            let delta = ScrollDelta::Pixels(point(px(0.), px(-20.)));
            window.scroll("deck-lines", delta, cx)
        })
        .unwrap();
    ui.frame();
    assert!(!ui.has("card-preview"));
}

#[gpui_kit::test]
fn a_deck_as_a_grid(cx: &mut TestAppContext) {
    let (mut ui, _, deck) = with_deck(cx);
    ui.edit(|c| {
        for i in 1..6 {
            decks::add_card(c, &deck, &decks::Slot::new(Board::Main, card_id(i)), 1).unwrap();
        }
        decks::add_card(c, &deck, &decks::Slot::new(Board::Sideboard, card_id(0)), 1).unwrap();
    });
    let row = format!("row-main-{}", card_id(0));
    let tile = format!("tile-main-{}", card_id(0));
    ui.frame();
    assert!(ui.has(&row) && !ui.has(&tile));
    ui.click_id(("deck-layout", 2usize));
    assert!(!ui.has(&row));
    ui.hover(&tile);
    assert!(!ui.has("card-preview"));

    // The same controls as in the table.
    ui.click(&format!("inc-main-{}", card_id(0)));
    assert_eq!(ui.deck(), Some(("Burn".into(), 8)));
    ui.click(&format!("dec-main-{}", card_id(0)));
    assert_eq!(ui.deck(), Some(("Burn".into(), 7)));
    ui.click(&tile);
    assert_eq!(ui.card(), Some(card_id(0)));
    ui.press("escape");

    // The tiles and what's under them stay clear of the sidebar.
    for width in [app::MIN_WINDOW_WIDTH, 1280., 2000.] {
        ui.resize(width, 1600.);
        let sidebar = px(width - 320.);
        for i in 0..6 {
            let id = |what: &str| SharedString::from(format!("{what}-main-{}", card_id(i)));
            if !ui.has(&id("tile")) {
                continue;
            }
            let (tile, menu) = (ui.bounds(id("tile")), ui.bounds(id("menu")));
            assert!(tile.right() <= sidebar, "{i} at {width}: {tile:?}");
            assert!(menu.right() <= tile.right(), "{i} at {width}: {menu:?}");
        }
        // The deck's name keeps some room.
        assert!(ui.bounds("deck-title").size.width >= px(30.), "{width}");
    }

    // Decks open the same way from now on, also after quitting: it's in the
    // database.
    let saved = |ui: &Ui| ui.db(|c| settings::get(c, "deck_layout").unwrap());
    assert_eq!(saved(&ui).as_deref(), Some("grid"));
    ui.click("deck-back");
    ui.open_deck(&deck);
    assert!(ui.has(&tile));
    ui.click_id(("deck-layout", 0usize));
    assert!(ui.has(&row) && !ui.has(&tile));
    assert_eq!(saved(&ui).as_deref(), Some("table"));
}

#[gpui_kit::test]
fn game_changers_are_marked(cx: &mut TestAppContext) {
    fn mark(conn: &Connection) {
        let sql = "UPDATE cards SET game_changer = 1 WHERE id = ?1";
        conn.execute(sql, [card_id(2)]).unwrap();
    }
    let setup = Setup {
        data: Some(mark),
        catalog: Some(mark),
        ..Setup::default()
    };
    let mut ui = open(cx, setup);
    let deck = ui.db(|c| decks::create_deck(c, "Burn", None).unwrap().id);
    ui.edit(|c| {
        for i in [0, 2] {
            decks::add_card(c, &deck, &decks::Slot::new(Board::Main, card_id(i)), 1).unwrap();
        }
    });
    ui.open_deck(&deck);
    let mark = |what: &str, i| format!("game-changer-{what}{}", card_id(i));

    // In the table, in stacks, and on the images of the grid.
    for (layout, what) in [(0usize, "main-"), (1, "dot-main-"), (2, "")] {
        ui.click_id(("deck-layout", layout));
        assert!(ui.has(&mark(what, 2)), "{layout}");
        assert!(!ui.has(&mark(what, 0)), "{layout}");
    }
    ui.click(&format!("tile-main-{}", card_id(0)));
    ui.sees_no("Game changer");
    ui.press("escape");
    ui.click(&format!("tile-main-{}", card_id(2)));
    ui.sees("Game changer");
}

#[gpui_kit::test]
fn a_commander_deck_has_a_bracket(cx: &mut TestAppContext) {
    let setup = Setup {
        data: Some(a_game_changer),
        ..Setup::default()
    };
    let mut ui = open(cx, setup);
    let [commander, modern, none] = [Some("commander"), Some("modern"), None]
        .map(|format| ui.db(|c| decks::create_deck(c, "Burn", format).unwrap().id));
    let add = |ui: &mut Ui, deck: &str, board, card, copies| {
        let slot = decks::Slot::new(board, card_id(card));
        ui.edit(|c| decks::add_card(c, deck, &slot, copies).map(|_| ()).unwrap());
        ui.frame();
    };

    ui.open_deck(&commander);
    assert!(!ui.has("deck-bracket"), "nothing to go by");
    add(&mut ui, &commander, Board::Main, 0, 1);
    ui.sees("Battlecruiser");
    ui.sees("Around 8 turns of setup before losing");
    // Those that may go in don't count.
    add(&mut ui, &commander, Board::Maybe, 2, 1);
    ui.sees_no("game changer");
    add(&mut ui, &commander, Board::Commander, 2, 1);
    ui.sees("1 game changer");
    ui.sees("Clash");
    ui.sees("3+");
    add(&mut ui, &commander, Board::Main, 2, 3);
    ui.sees("4 game changers");
    ui.sees("High-Power");
    ui.sees("4+");
    assert!(!ui.has("bracket-no-combos"), "nowhere to get them");

    // Short windows only have room for the bracket: the rest is in a tooltip.
    ui.resize(app::MIN_WINDOW_WIDTH, 480.);
    ui.sees("High-Power");
    ui.sees_no("4 game changers");
    ui.hover("bracket-estimate");
    ui.wait(1.);
    ui.sees("By Wizards' beta brackets of Dec 14, 2026");
    ui.sees("Around 5 turns of setup before losing");
    ui.sees("4 game changers");
    ui.resize(1280., 1000.);
    ui.hover("deck-back");
    ui.wait(1.);
    ui.sees("4 game changers");
    ui.sees_no("Card B");
    ui.hover("bracket-game-changers");
    ui.wait(1.);
    ui.sees("Card B");

    ui.click("deck-back");
    ui.open_deck(&modern);
    add(&mut ui, &modern, Board::Main, 2, 1);
    assert!(!ui.has("deck-bracket"));

    ui.click("deck-back");
    ui.open_deck(&none);
    assert!(!ui.has("deck-bracket"));
    add(&mut ui, &none, Board::Main, 2, 1);
    ui.sees("1 game changer");
}

/// The open deck's main cards as the database has them: finish and copies of
/// each printing, by catalog index.
fn finishes_in(ui: &Ui, deck: &str) -> Vec<(usize, Finish, u32)> {
    let list = ui.db(|c| decks::deck(c, deck).unwrap().unwrap());
    let index = |id: &str| (0..).find(|&i| card_id(i) == id).unwrap();
    (list.cards.iter())
        .filter(|c| c.board == Board::Main)
        .map(|c| (index(&c.card_id), c.finish, c.quantity))
        .collect()
}

/// Every kind of card in the main deck, six of the test catalog's.
fn mixed_deck(ui: &mut Ui, deck: &str) {
    ui.db(|c| {
        for (i, (line, cmc, usd)) in [
            ("Instant", 3, Some(2.5)),
            ("Creature — Elf", 1, None),
            ("Creature — Elf", 2, Some(10.)),
            ("Land", 0, Some(0.1)),
            ("Sorcery", 5, Some(1.)),
            ("Artifact", 2, Some(4.)),
        ]
        .into_iter()
        .enumerate()
        {
            c.execute(
                "UPDATE cards SET type_line = ?2, cmc = ?3, usd = ?4 WHERE id = ?1",
                (card_id(i), line, cmc, usd),
            )
            .unwrap();
        }
    });
    ui.edit(|c| {
        for i in 1..6 {
            decks::add_card(c, deck, &decks::Slot::new(Board::Main, card_id(i)), 1).unwrap();
        }
    });
    ui.frame();
}

/// Where the main deck's cards are, top to bottom, by catalog index.
fn from_top(ui: &mut Ui, element: &str) -> Vec<usize> {
    let mut at: Vec<(f32, usize)> = (0..6)
        .map(|i| {
            let id = SharedString::from(format!("{element}-main-{}", card_id(i)));
            (ui.bounds(id).top().into(), i)
        })
        .collect();
    at.sort_by(|a, b| a.0.total_cmp(&b.0));
    at.into_iter().map(|(_, i)| i).collect()
}

#[gpui_kit::test]
fn a_deck_in_stacks(cx: &mut TestAppContext) {
    let (mut ui, _, deck) = with_deck(cx);
    mixed_deck(&mut ui, &deck);
    ui.pick("deck-group", 7);
    ui.click_id(("deck-layout", 1usize));
    // One pile, each card a strip under the one before.
    let order = from_top(&mut ui, "tile");
    let tile = |i: usize| format!("tile-main-{}", card_id(i));
    let (first, next) = (tile(order[0]), tile(order[1]));
    let last = tile(order[5]);
    let bounds = ui.bounds(SharedString::from(first.clone()));
    let below = ui.bounds(SharedString::from(next));
    assert_eq!(bounds.bottom(), below.top());
    assert_eq!(bounds.left(), below.left());
    assert!(ui.bounds(SharedString::from(last.clone())).size.height > px(200.));

    // The covered ones show next to the pile, with their buttons.
    let add = format!("inc-main-{}", card_id(order[0]));
    assert!(!ui.has(&add));
    ui.hover(&first);
    let preview = ui.bounds("card-preview");
    assert!(preview.left() >= bounds.right());
    ui.click(&add);
    assert_eq!(ui.deck(), Some(("Burn".into(), 8)));
    ui.hover(&last);
    assert!(!ui.has("card-preview"));
    ui.click(&first);
    assert!(ui.card().is_some());
    ui.press("escape");

    // By type they're in several piles, clear of the sidebar.
    ui.pick("deck-group", 1);
    for width in [app::MIN_WINDOW_WIDTH, 1280., 2000.] {
        ui.resize(width, 1800.);
        for i in 0..6 {
            let bounds = ui.bounds(SharedString::from(tile(i)));
            assert!(
                bounds.right() <= px(width - 320.),
                "{i} at {width}: {bounds:?}"
            );
        }
    }

    // How many there are is a button with the card's menu.
    let menu = format!("menu-main-{}", card_id(3));
    ui.pick(&menu, 5);
    assert!(finishes_in(&ui, &deck).contains(&(3, Finish::Foil, 1)));
}

#[gpui_kit::test]
fn a_deck_as_a_table(cx: &mut TestAppContext) {
    let (mut ui, _, deck) = with_deck(cx);
    mixed_deck(&mut ui, &deck);
    ui.pick("deck-group", 7);
    ui.click_id(("deck-layout", 0usize));
    ui.sees("$10.00");

    // The headers sort, the other way round the second time. Cards without a
    // price are last either way.
    ui.click("sort-Price");
    assert_eq!(from_top(&mut ui, "row"), [2, 5, 0, 4, 3, 1]);
    ui.click("sort-Price");
    assert_eq!(from_top(&mut ui, "row"), [3, 4, 0, 5, 2, 1]);
    ui.click("sort-Cost");
    assert_eq!(from_top(&mut ui, "row"), [1, 2, 5, 0, 4, 3]);

    // The same way for the next deck.
    let saved = |ui: &Ui, name: &str| ui.db(|c| settings::get(c, name).unwrap());
    assert_eq!(saved(&ui, "deck_layout").as_deref(), Some("table"));
    assert_eq!(saved(&ui, "deck_sort").as_deref(), Some("mana_value"));
    assert_eq!(saved(&ui, "deck_group").as_deref(), Some("nothing"));
    ui.click("deck-back");
    ui.open_deck(&deck);
    assert_eq!(from_top(&mut ui, "row"), [1, 2, 5, 0, 4, 3]);

    // The hovered card shows right after the names, clear of the buttons, or
    // beside the row if the table is too narrow for that.
    let id = |what: &str| SharedString::from(format!("{what}-main-{}", card_id(1)));
    for width in [app::MIN_WINDOW_WIDTH, 1280., 2000.] {
        ui.resize(width, 900.);
        ui.hover(&id("row"));
        let (row, preview) = (ui.bounds(id("row")), ui.bounds("card-preview"));
        let (names, menu) = (ui.bounds(id("inc")).right(), ui.bounds(id("menu")).left());
        assert!(names < row.left() + px(100.), "{width}: {names:?}");
        assert!(preview.left() > names + px(50.), "{width}: {preview:?}");
        assert!(preview.right() <= menu, "{width}: {preview:?}");
    }
    for width in [app::MIN_WINDOW_WIDTH, 1280., 2000.] {
        ui.resize(width, 900.);
        let menu = ui.bounds(SharedString::from(format!("menu-main-{}", card_id(1))));
        let row = ui.bounds(SharedString::from(format!("row-main-{}", card_id(1))));
        assert!(menu.right() <= row.right(), "{width}: {menu:?}");
        assert!(row.right() <= px(width - 320.), "{width}");
    }
}

#[gpui_kit::test]
fn a_deck_is_grouped_and_sorted(cx: &mut TestAppContext) {
    let (mut ui, _, deck) = with_deck(cx);
    mixed_deck(&mut ui, &deck);
    ui.sees("Creatures (2)");
    assert_eq!(from_top(&mut ui, "row"), [1, 2, 0, 4, 5, 3]);
    ui.pick("deck-group", 3);
    ui.sees("Mana value 5 (1)");
    ui.sees_no("Creatures (2)");
    assert_eq!(from_top(&mut ui, "row"), [1, 2, 5, 0, 4, 3]);
    // Most copies first.
    ui.pick("deck-group", 7);
    ui.pick("deck-sort", 7);
    assert_eq!(from_top(&mut ui, "row")[0], 0);
    // The last item turns it round.
    ui.pick("deck-sort", 8);
    assert_eq!(from_top(&mut ui, "row")[5], 0);
}

/// The cards' categories in a deck, by catalog index.
fn categories_in(conn: &Connection, deck: &str) -> Vec<(usize, Vec<String>)> {
    let list = decks::deck(conn, deck).unwrap().unwrap();
    let mut cards: Vec<(usize, Vec<String>)> = (list.cards.into_iter())
        .filter(|c| !c.categories.is_empty())
        .map(|c| {
            let ix = (0..6).find(|&i| card_id(i) == c.card_id).unwrap();
            (ix, c.categories)
        })
        .collect();
    cards.sort();
    cards
}

/// What [`categories_in`] gives for cards with these.
fn with_categories(cards: &[(usize, &[&str])]) -> Vec<(usize, Vec<String>)> {
    (cards.iter())
        .map(|(ix, names)| (*ix, names.iter().map(|n| n.to_string()).collect()))
        .collect()
}

fn give(conn: &Connection, deck: &str, card: usize, names: &[&str]) {
    let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
    let list = decks::deck(conn, deck).unwrap().unwrap();
    let card = (list.cards.iter())
        .find(|c| c.card_id == card_id(card))
        .unwrap();
    decks::categories::add(conn, deck, &card.oracle_id, &names).unwrap();
}

/// [`mixed_deck`], but no two of its cards are printings of the same one: those
/// have the same categories.
fn with_six_cards(cx: &mut TestAppContext) -> (Ui<'_>, Other, String) {
    let (mut ui, other, deck) = with_deck(cx);
    ui.db(|c| {
        for i in [1, 3, 5] {
            c.execute(
                "UPDATE cards SET oracle_id = ?2 WHERE id = ?1",
                (card_id(i), oracle_of(100 + i)),
            )
            .unwrap();
        }
    });
    mixed_deck(&mut ui, &deck);
    (ui, other, deck)
}

#[gpui_kit::test]
fn cards_get_categories_from_their_menu(cx: &mut TestAppContext) {
    let (mut ui, other, deck) = with_six_cards(cx);
    ui.resize(2000., 900.);
    assert!(!ui.has("category-hint"));
    ui.pick("deck-group", 2);
    ui.sees("Uncategorized (6)");
    ui.sees("Lands (1)");
    assert!(ui.has("category-hint"), "there are none yet");

    // After the ways to move it and the finish; the usual ones are offered.
    let menu = format!("menu-main-{}", card_id(1));
    ui.pick_category(&menu, 6, 1);
    assert_eq!(
        ui.db(|c| categories_in(c, &deck)),
        with_categories(&[(1, &["Ramp"])])
    );
    ui.sees("Ramp (1)");
    ui.sees("Uncategorized (5)");
    assert!(!ui.has("category-hint"));

    // New ones, several at once. Those it has are kept, however they're
    // written. After the deck's own one there are five usual ones.
    ui.pick_category(&menu, 6, 7);
    assert!(ui.has("name-form-ok"));
    ui.input("Mana elves, ramp");
    ui.press("enter");
    let both = with_categories(&[(1, &["Mana elves", "Ramp"])]);
    assert_eq!(ui.db(|c| categories_in(c, &deck)), both);
    ui.sees("Mana elves (1)");
    ui.sees("Ramp (1)");
    ui.sees("Uncategorized (5)");
    ui.sees("Mana elves, Ramp");
    // It's in both, and still one card of the deck.
    let (row, again) = (
        format!("row-main-{}", card_id(1)),
        format!("row-main-{}-again-1", card_id(1)),
    );
    assert!(ui.has(&row) && ui.has(&again));
    assert_eq!(ui.deck(), Some(("Burn".into(), 7)));
    ui.hover(&again);
    let (preview, at) = (
        ui.bounds("card-preview"),
        ui.bounds(SharedString::from(again.clone())),
    );
    assert!(preview.top() <= at.bottom() && preview.bottom() >= at.top());
    ui.pick(&format!("menu-main-{}-again-1", card_id(1)), 1);
    assert!(!ui.has(&again), "it left the main deck");
    assert!(ui.has(&format!("row-side-{}", card_id(1))));

    // They're the card's, whatever its board, and on every device.
    assert_eq!(ui.db(|c| categories_in(c, &deck)), both);
    ui.wait(4.);
    other.sync();
    assert_eq!(categories_in(&other.conn, &deck), both);

    // A blank one is refused.
    assert_eq!(ui.notifications(), 0);
    ui.pick_category(&format!("menu-main-{}", card_id(2)), 6, 8);
    ui.input("#,");
    ui.press("enter");
    assert_eq!(ui.notifications(), 1);
}

#[gpui_kit::test]
fn picking_a_category_again_takes_it(cx: &mut TestAppContext) {
    let (mut ui, _, deck) = with_six_cards(cx);
    ui.edit(|c| {
        give(c, &deck, 1, &["Elves", "Ramp"]);
        give(c, &deck, 2, &["Elves"]);
    });
    ui.frame();
    let menu = format!("menu-main-{}", card_id(1));
    // The deck's are first, in order.
    ui.pick_category(&menu, 6, 1);
    let left = with_categories(&[(1, &["Ramp"]), (2, &["Elves"])]);
    assert_eq!(ui.db(|c| categories_in(c, &deck)), left);
    ui.pick_category(&menu, 6, 1);
    let both = with_categories(&[(1, &["Elves", "Ramp"]), (2, &["Elves"])]);
    assert_eq!(ui.db(|c| categories_in(c, &deck)), both);
}

#[gpui_kit::test]
fn a_decks_categories_are_renamed_merged_and_deleted(cx: &mut TestAppContext) {
    let (mut ui, _, deck) = with_six_cards(cx);
    ui.edit(|c| {
        give(c, &deck, 1, &["Ramp"]);
        give(c, &deck, 2, &["Ramp"]);
        give(c, &deck, 4, &["Draw"]);
    });
    ui.pick("deck-group", 2);
    ui.sees("Ramp (2)");

    ui.pick("category-Ramp", 1);
    ui.input(" early");
    ui.press("enter");
    ui.sees("Ramp early (2)");
    assert!(!ui.has("category-Ramp"));

    // With the name of another one they become one, after asking.
    let renamed = |ui: &mut Ui| {
        ui.pick("category-Draw", 1);
        for _ in 0.."Draw".len() {
            ui.press("backspace");
        }
        ui.input("ramp EARLY");
        ui.press("enter");
        assert!(!ui.has("name-form-ok") && ui.has("ok"), "it asks");
    };
    renamed(&mut ui);
    ui.press("escape");
    ui.sees("Draw (1)");
    renamed(&mut ui);
    ui.press("enter");
    ui.sees("Ramp early (3)");
    ui.sees_no("Draw (1)");

    // The cards outlive it.
    ui.pick("category-Ramp early", 2);
    ui.press("enter");
    ui.sees("Uncategorized (6)");
    assert_eq!(ui.db(|c| categories_in(c, &deck)), []);
    assert_eq!(ui.deck(), Some(("Burn".into(), 7)));
}

#[gpui_kit::test]
fn a_card_in_two_categories_is_drawn_in_both(cx: &mut TestAppContext) {
    let (mut ui, _, deck) = with_six_cards(cx);
    ui.edit(|c| {
        give(c, &deck, 1, &["Ramp", "Win"]);
        give(c, &deck, 2, &["Win"]);
    });
    ui.resize(1600., 2400.);
    ui.pick("deck-group", 2);
    for layout in 0..3usize {
        ui.click_id(("deck-layout", layout));
        let element = if layout == 0 { "row" } else { "tile" };
        let first = format!("{element}-main-{}", card_id(1));
        let again = format!("{first}-again-1");
        let (one, other) = (
            ui.bounds(SharedString::from(first.clone())),
            ui.bounds(SharedString::from(again.clone())),
        );
        assert!(!one.intersects(&other), "{layout}: {one:?} {other:?}");

        // Opened from either, the next card is the same, and it's gone past
        // once.
        for id in [&first, &again] {
            ui.click(id);
            assert_eq!(ui.card(), Some(card_id(1)));
            assert_eq!(ui.steps(), [Some(false), Some(true)]);
            ui.press("down");
            assert_eq!(ui.card(), Some(card_id(2)));
            for _ in 0..6 {
                ui.press("down");
            }
            assert_eq!(ui.card(), Some(card_id(3)), "the land is last");
            ui.press("escape");
        }
    }
}

#[gpui_kit::test]
fn an_open_card_changes_its_categories(cx: &mut TestAppContext) {
    let (mut ui, _, deck) = with_six_cards(cx);
    ui.edit(|c| give(c, &deck, 2, &["Elves"]));
    ui.frame();
    ui.click(&format!("row-main-{}", card_id(1)));
    ui.sees_no("Main deck · ");
    // The menu leaves the button free, and the pointer with it.
    ui.click("slot-categories");
    let (menu, button) = (ui.bounds("popup-menu"), ui.bounds("slot-categories"));
    assert!(menu.bottom() <= button.top(), "{menu:?} {button:?}");
    ui.press("escape");
    ui.pick("slot-categories", 1);
    ui.sees("Main deck · Elves");
    // The keys still go through the cards.
    ui.press("down");
    assert_eq!(ui.card(), Some(card_id(2)));
    ui.sees("Main deck · Elves");
    ui.pick("slot-categories", 1);
    ui.sees_no("Main deck · ");
    ui.pick("slot-categories", 8);
    ui.input("Win");
    ui.press("enter");
    ui.sees("Main deck · Win");
    assert_eq!(
        ui.db(|c| categories_in(c, &deck)),
        with_categories(&[(1, &["Elves"]), (2, &["Win"])])
    );

    // Not for one that's gone.
    ui.click("slot-remove");
    ui.sees("In Burn: 0");
    assert!(!ui.has("slot-categories"));
}

#[gpui_kit::test]
fn a_deck_is_copied_with_its_categories(cx: &mut TestAppContext) {
    let (mut ui, _, deck) = with_deck(cx);
    ui.edit(|c| give(c, &deck, 0, &["Burn", "Win"]));
    ui.frame();
    ui.pick("deck-export", 3);
    let copied = ui.clipboard().unwrap();
    assert!(
        copied.contains("Card A") && copied.contains("[Burn,Win]"),
        "{copied}"
    );
    // Once the notification is out of the way.
    ui.wait(10.);
    ui.pick("deck-export", 4);
    let copied = ui.clipboard().unwrap();
    assert!(
        copied.contains("Card A") && copied.contains("#Burn #Win"),
        "{copied}"
    );
}

#[gpui_kit::test]
fn foil_copies_are_their_own(cx: &mut TestAppContext) {
    let (mut ui, other, deck) = with_deck(cx);
    ui.db(|c| {
        c.execute(
            "UPDATE cards SET usd = 1, usd_foil = 5 WHERE id = ?1",
            [card_id(0)],
        )
        .unwrap()
    });
    let menu = format!("menu-main-{}", card_id(0));
    let foil_menu = format!("{menu}-foil");
    // After the five ways to move them.
    ui.pick(&menu, 6);
    assert_eq!(
        finishes_in(&ui, &deck),
        [(0, Finish::Nonfoil, 1), (0, Finish::Foil, 1)]
    );
    ui.sees("$6.00");
    ui.sees("Foil");
    ui.click(&format!("inc-main-{}-foil", card_id(0)));
    // Both are on other devices too.
    ui.wait(4.);
    other.sync();
    let list = decks::deck(&other.conn, &deck).unwrap().unwrap();
    let got: Vec<_> = list.cards.iter().map(|c| (c.finish, c.quantity)).collect();
    assert_eq!(got, [(Finish::Nonfoil, 1), (Finish::Foil, 2)]);

    // The open card is about the copies it was opened from.
    ui.click(&format!("row-main-{}-foil", card_id(0)));
    ui.sees("In Burn: 2");
    ui.sees("Main deck · Foil");
    ui.click("slot-remove");
    ui.sees("In Burn: 1");
    ui.click("slot-finish");
    assert_eq!(finishes_in(&ui, &deck), [(0, Finish::Nonfoil, 2)]);
    ui.sees("In Burn: 2");
    ui.sees_no("Main deck · Foil");
    assert!(!ui.has(&foil_menu));
}

#[gpui_kit::test]
fn a_deck_lists_its_tokens(cx: &mut TestAppContext) {
    let (mut ui, _, _) = with_deck(cx);
    ui.click_id(("deck-pane", 1usize));
    ui.sees("No tokens in the catalog yet");
    ui.db(|c| {
        c.execute(
            "UPDATE cards SET type_line = 'Token Creature — Elf' WHERE id = ?1",
            [card_id(4)],
        )
        .unwrap();
        c.execute(
            "INSERT INTO card_tokens (card_id, token_id) VALUES (?1, ?2)",
            [card_id(2), card_id(4)],
        )
        .unwrap();
    });
    ui.edit(|_| ());
    ui.sees("No tokens needed");
    ui.db(|c| {
        c.execute(
            "INSERT INTO card_tokens (card_id, token_id) VALUES (?1, ?2)",
            [card_id(0), card_id(4)],
        )
        .unwrap();
    });
    ui.edit(|c| {
        collection::add(c, &Slot::new(card_id(4)), 2)
            .map(drop)
            .unwrap()
    });
    ui.sees("Tokens · 1");
    ui.sees("For Card A");
    ui.sees("You own 2");
    ui.click(&format!("token-{}", card_id(4)));
    assert_eq!(ui.card(), Some(card_id(4)));
}

#[gpui_kit::test]
fn a_deck_has_a_primer(cx: &mut TestAppContext) {
    let (mut ui, other, deck) = with_deck(cx);
    let written = |ui: &Ui| ui.db(|c| decks::deck(c, &deck).unwrap().unwrap().deck.description);
    ui.click_id(("deck-pane", 2usize));
    ui.click("primer-write");
    ui.input("Cast [[Card A]].");

    // Typing isn't lost to a change from elsewhere, nor to a look at the cards.
    other.edit(|c| rename(c, &deck, "Burn 2"));
    ui.wait(62.);
    assert_eq!(ui.deck(), Some(("Burn 2".into(), 2)));
    ui.click_id(("deck-pane", 0usize));
    ui.click_id(("deck-pane", 2usize));
    ui.click("primer-save");
    assert_eq!(written(&ui), "Cast [[Card A]].");
    assert!(ui.has("deck-primer") && !ui.has("primer-save"));

    // Its cards open, as the deck has them.
    ui.in_editor(|editor, window, cx| editor.follow_link("card:0", window, cx));
    ui.sees("In Burn 2: 2");
    ui.press("escape");

    // Leaving saves; cancelling asks, as it doesn't.
    ui.click("primer-edit");
    ui.input("Win. ");
    ui.click("deck-back");
    let now = written(&ui);
    assert!(now.contains("Win. "), "{now:?}");
    ui.open_deck(&deck);
    ui.click_id(("deck-pane", 2usize));
    ui.click("primer-edit");
    ui.input("Lose. ");
    ui.click("primer-cancel");
    ui.press("enter");
    assert!(!ui.has("primer-save"));
    assert_eq!(written(&ui), now);

    // Nor is it written back when it's the same.
    ui.click("primer-edit");
    let before = ui.db(|c| decks::deck(c, &deck).unwrap().unwrap().deck.updated_at);
    ui.click("primer-save");
    let after = ui.db(|c| decks::deck(c, &deck).unwrap().unwrap().deck.updated_at);
    assert_eq!(before, after);
}

/// Make every change to a deck fail, or work again.
fn break_decks(ui: &Ui, broken: bool) {
    ui.db(|c| {
        c.execute_batch(match broken {
            true => {
                "CREATE TEMP TRIGGER broken BEFORE UPDATE ON main.decks
                 BEGIN SELECT RAISE(ABORT, 'disk full'); END"
            }
            false => "DROP TRIGGER broken",
        })
        .unwrap()
    });
}

impl Ui<'_> {
    /// Click `id` while the decks are being loaded again.
    fn click_during_a_reload(&mut self, id: &str) {
        let id = SharedString::from(id.to_string());
        self.window
            .update(self.cx, |_, window, cx| {
                window.click(id, cx);
                user_data::Revision::decks_changed(cx);
            })
            .unwrap();
        self.frame();
    }
}

#[gpui_kit::test(iterations = 20)]
fn a_primer_that_cant_be_saved_stays(cx: &mut TestAppContext) {
    let (mut ui, _, deck) = with_deck(cx);
    ui.click_id(("deck-pane", 2usize));
    ui.click("primer-write");
    ui.input("Win.");
    break_decks(&ui, true);
    ui.click_during_a_reload("primer-save");
    assert!(ui.has("primer-save"));
    assert_eq!(ui.notifications(), 1);
    break_decks(&ui, false);
    ui.click("primer-save");
    assert!(!ui.has("primer-save"));
    let saved = ui.db(|c| decks::deck(c, &deck).unwrap().unwrap().deck);
    assert_eq!(saved.description, "Win.");
}

#[gpui_kit::test(iterations = 20)]
fn a_banner_that_cant_be_saved_stays(cx: &mut TestAppContext) {
    let (mut ui, _, deck) = with_deck(cx);
    ui.edit(with_art);
    ui.frame();
    ui.pick("deck-more", 4);
    ui.press("down");
    break_decks(&ui, true);
    ui.click_during_a_reload("banner-save");
    assert!(ui.has("banner-handle"));
    break_decks(&ui, false);
    ui.click("banner-save");
    assert!(!ui.has("banner-handle"));
    let saved = ui.db(|c| decks::deck(c, &deck).unwrap().unwrap().deck);
    assert!(saved.banner_position.is_some());
}

#[gpui_kit::test(iterations = 20)]
fn an_earlier_save_doesnt_end_moving_the_banner_again(cx: &mut TestAppContext) {
    let (mut ui, _, _) = with_deck(cx);
    ui.edit(with_art);
    ui.frame();
    // One step down can be saved, two can't.
    ui.db(|c| {
        c.execute_batch(
            "CREATE TEMP TRIGGER broken BEFORE UPDATE ON main.decks
             WHEN new.banner_position > 120 BEGIN SELECT RAISE(ABORT, 'disk full'); END",
        )
        .unwrap()
    });
    let editor = {
        let app = ui.app.clone();
        ui.cx.update(|cx| app.read(cx).editor().unwrap())
    };
    // All before the first is written.
    for keys in [&["down", "enter", "escape"][..], &["down", "down", "enter"]] {
        ui.window
            .update(ui.cx, |_, window, cx| {
                editor.update(cx, |editor, cx| editor.move_banner(window, cx));
                window.render_frame(cx);
                for key in keys {
                    window.press(key, cx);
                }
            })
            .unwrap();
    }
    ui.frame();
    assert_eq!(ui.notifications(), 1);
    assert!(ui.has("banner-handle"));
}

#[test]
fn settings_that_cant_be_saved_stay_queued() {
    let user = UserData::from_connection(testkit::device());
    let saved = || user.with(|c| ["a", "b"].map(|name| settings::get(c, name).unwrap()));
    let some = |a: &str, b: &str| [Some(a.to_string()), Some(b.to_string())];
    user.with(|c| {
        c.execute_batch(
            "CREATE TEMP TRIGGER broken BEFORE INSERT ON main.user_meta
             WHEN new.key = 'setting.b' BEGIN SELECT RAISE(ABORT, 'disk full'); END",
        )
        .unwrap()
    });
    user.queue_settings([("a", "1".into()), ("b", "1".into())]);
    assert!(user.save_settings().is_err());
    assert_eq!(saved(), [None, None]);
    assert_eq!(user.settings(["a", "b"]).unwrap(), some("1", "1"));

    user.queue_settings([("a", "2".into())]);
    user.with(|c| c.execute_batch("DROP TRIGGER broken").unwrap());
    user.save_settings().unwrap();
    assert_eq!(saved(), some("2", "1"));
}

#[gpui_kit::test]
fn a_primer_thats_too_long_is_kept_as_a_draft(cx: &mut TestAppContext) {
    let (mut ui, _, deck) = with_deck(cx);
    let saved = |ui: &Ui| ui.db(|c| decks::deck(c, &deck).unwrap().unwrap().deck.description);
    let draft = |ui: &Ui| {
        ui.user
            .deck_page(&deck, Marketplace::default())
            .unwrap()
            .unwrap()
            .primer_draft
    };
    // As long as they get.
    let full =
        "Win now!\n".repeat(MAX_DECK_DESCRIPTION / 9 + 1)[..MAX_DECK_DESCRIPTION].to_string();
    ui.edit(|c| {
        let update = DeckUpdate {
            description: Some(full.clone()),
            ..DeckUpdate::default()
        };
        decks::update_deck(c, &deck, &update).unwrap();
    });
    ui.frame();
    ui.click_id(("deck-pane", 2usize));
    ui.click("primer-edit");
    ui.input("ab");
    ui.click("deck-back");
    assert_eq!(saved(&ui), full);
    let kept = draft(&ui).unwrap();
    assert_eq!(kept.len(), MAX_DECK_DESCRIPTION + 2);

    // It's still there to go on with, or to drop.
    ui.open_deck(&deck);
    ui.click_id(("deck-pane", 2usize));
    ui.click("primer-edit");
    ui.input("c");
    ui.click("deck-back");
    assert_eq!(draft(&ui).unwrap().len(), MAX_DECK_DESCRIPTION + 3);
    ui.open_deck(&deck);
    ui.click_id(("deck-pane", 2usize));
    ui.click("primer-edit");
    ui.click("primer-cancel");
    ui.press("enter");
    assert_eq!(draft(&ui), None);
    assert_eq!(saved(&ui), full);

    // Saving one that fits replaces it.
    ui.user.set_primer_draft(&deck, Some("Short")).unwrap();
    ui.edit(|_| ());
    ui.frame();
    ui.click("primer-edit");
    ui.click("primer-save");
    assert_eq!((saved(&ui).as_str(), draft(&ui)), ("Short", None));

    // So does going back to what's saved.
    ui.user.set_primer_draft(&deck, Some("Shorter")).unwrap();
    ui.edit(|_| ());
    ui.frame();
    ui.click("primer-edit");
    ui.press("secondary-a");
    ui.input("Short");
    ui.click("deck-back");
    assert_eq!((saved(&ui).as_str(), draft(&ui)), ("Short", None));
}

#[gpui_kit::test(iterations = 20)]
fn the_last_view_picked_is_kept(cx: &mut TestAppContext) {
    let (mut ui, _, _) = with_deck(cx);
    ui.window
        .update(ui.cx, |_, window, cx| {
            for layout in [1usize, 0, 2] {
                window.click(("deck-layout", layout), cx);
            }
            window.click("deck-back", cx);
        })
        .unwrap();
    ui.frame();
    let saved = ui.db(|c| settings::get(c, "deck_layout").unwrap());
    assert_eq!(saved.as_deref(), Some("grid"));
}

#[gpui_kit::test(iterations = 20)]
fn a_finish_changed_during_a_reload_stays(cx: &mut TestAppContext) {
    let (mut ui, _, _) = with_deck(cx);
    ui.click(&format!("row-main-{}", card_id(0)));
    ui.sees("In Burn: 2");
    // The load begins before the click, and may end before what it writes.
    ui.cx.update(user_data::Revision::decks_changed);
    ui.window
        .update(ui.cx, |_, window, cx| window.click("slot-finish", cx))
        .unwrap();
    ui.frame();
    ui.sees("In Burn: 2");
    ui.sees("Main deck · Foil");
    ui.click("slot-add");
    ui.sees("In Burn: 3");
}

#[gpui_kit::test]
fn a_deck_has_a_banner(cx: &mut TestAppContext) {
    let (mut ui, other, deck) = with_deck(cx);
    ui.edit(with_art);
    let picked = |ui: &Ui| ui.db(|c| decks::deck(c, &deck).unwrap().unwrap().deck.banner_card_id);
    let choose = |ui: &mut Ui| {
        ui.in_editor(|editor, window, cx| editor.choose_banner(window, cx));
        ui.frame();
    };
    // Its own cards come first, and there's nothing to go back from.
    choose(&mut ui);
    assert!(ui.has(&format!("art-{}", card_id(0))));
    assert!(!ui.has(&format!("art-{}", card_id(2))));
    assert!(!ui.has("art-remove"));
    ui.click("art-cancel");
    assert_eq!(picked(&ui), None);

    // Any other card can be found, and the pick reaches other devices.
    choose(&mut ui);
    ui.input("Card B");
    ui.wait(1.);
    ui.click(&format!("art-{}", card_id(2)));
    assert_eq!(picked(&ui), Some(card_id(2)));
    ui.wait(62.);
    let there = || {
        other.sync();
        let list = decks::deck(&other.conn, &deck).unwrap().unwrap();
        list.deck.banner_card_id
    };
    assert_eq!(there(), Some(card_id(2)));

    choose(&mut ui);
    ui.click("art-remove");
    assert_eq!(picked(&ui), None);
    ui.wait(62.);
    assert_eq!(there(), None);
}

#[gpui_kit::test]
fn a_banner_can_be_moved(cx: &mut TestAppContext) {
    let (mut ui, other, deck) = with_deck(cx);
    ui.edit(with_art);
    let saved = |ui: &Ui| ui.db(|c| decks::deck(c, &deck).unwrap().unwrap().deck.banner_position);
    let start = |ui: &mut Ui| {
        ui.pick("deck-more", 4);
        assert!(ui.has("banner-handle"));
    };
    ui.frame();
    // Nothing to reset yet, and nothing changes until it's saved.
    start(&mut ui);
    assert!(!ui.has("banner-reset"));
    ui.press("down");
    ui.press("down");
    ui.press("escape");
    assert!(!ui.has("banner-handle"));
    assert_eq!(saved(&ui), None);
    start(&mut ui);
    ui.press("down");
    ui.click("banner-cancel");
    assert_eq!(saved(&ui), None);

    // With the keys, up to its edges, and on every device.
    start(&mut ui);
    for _ in 0..30 {
        ui.press("down");
    }
    ui.press("up");
    ui.press("enter");
    assert!(!ui.has("banner-handle"));
    assert_eq!(saved(&ui), Some(950));
    ui.wait(62.);
    let there = || {
        other.sync();
        let list = decks::deck(&other.conn, &deck).unwrap().unwrap();
        list.deck.banner_position
    };
    assert_eq!(there(), Some(950));

    // Back to the usual.
    start(&mut ui);
    ui.click("banner-reset");
    ui.click("banner-save");
    assert!(!ui.has("banner-handle"));
    assert_eq!(saved(&ui), None);
}

#[gpui_kit::test]
fn a_deck_explains_its_price(cx: &mut TestAppContext) {
    let (mut ui, _, deck) = with_deck(cx);
    ui.edit(|c| {
        c.execute("UPDATE cards SET usd = 3 WHERE id = ?1", [card_id(0)])
            .unwrap();
        decks::add_card(c, &deck, &decks::Slot::new(Board::Main, card_id(2)), 1).unwrap();
    });
    ui.sees("$6.00");
    ui.sees_no("Cheapest printings");
    ui.hover("deck-price");
    ui.wait(2.);
    ui.sees("Without basic lands");
    ui.sees("Cheapest printings");
    ui.sees("1 card has no known price");
    ui.sees_no("Sideboard\n");
}

#[gpui_kit::test]
fn a_deck_takes_the_cheapest_printings(cx: &mut TestAppContext) {
    let (mut ui, _, deck) = with_deck(cx);
    ui.edit(|c| {
        // Two printings of a card.
        c.execute(
            "UPDATE cards SET oracle_id = 'same', usd = iif(id = ?1, 3, 1) WHERE id IN (?1, ?2)",
            [card_id(0), card_id(1)],
        )
        .unwrap();
        c.execute("UPDATE main.deck_cards SET oracle_id = 'same'", [])
            .unwrap();
    });
    ui.sees("$6.00");
    ui.in_editor(DeckEditor::use_cheapest);
    assert_eq!(finishes_in(&ui, &deck), [(0, Finish::Nonfoil, 2)]);
    ui.click("ok");
    assert_eq!(finishes_in(&ui, &deck), [(1, Finish::Nonfoil, 2)]);
    assert_eq!(ui.notifications(), 1);
    ui.sees("$2.00");

    ui.in_editor(DeckEditor::use_cheapest);
    ui.click("ok");
    assert_eq!(ui.notifications(), 2, "says that there's nothing to change");
    assert_eq!(finishes_in(&ui, &deck), [(1, Finish::Nonfoil, 2)]);
}

#[gpui_kit::test]
fn a_deck_format_is_in_its_menu(cx: &mut TestAppContext) {
    let (mut ui, _, deck) = with_deck(cx);
    let format = |ui: &Ui| ui.db(|c| decks::deck(c, &deck).unwrap().unwrap().deck.format);
    assert_eq!(format(&ui), None);
    ui.click("deck-more");
    for key in ["down", "down", "enter", "enter"] {
        ui.press(key);
    }
    let picked = format(&ui).expect("a format");
    let name = scrollrack_core::model::format::display_name(&picked).unwrap();
    ui.sees(&format!("{name} · 2 cards"));
}

#[gpui_kit::test]
fn a_mana_curve_leaves_room_to_search(cx: &mut TestAppContext) {
    let (mut ui, _, _) = with_deck(cx);
    ui.resize(1280., 860.);
    assert!(ui.has("mana-curve"));
    ui.resize(app::MIN_WINDOW_WIDTH, 480.);
    assert!(!ui.has("mana-curve"));
}

#[gpui_kit::test]
fn a_deck_counts_its_types(cx: &mut TestAppContext) {
    let (mut ui, _, deck) = with_deck(cx);
    ui.db(|c| {
        for (i, kind) in ["Artifact Creature — Golem", "Battle — Siege", "Land"]
            .iter()
            .enumerate()
        {
            let id = card_id(i * 2);
            c.execute("UPDATE cards SET type_line = ?1 WHERE id = ?2", (kind, id))
                .unwrap();
        }
    });
    ui.edit(|c| {
        // Two creatures are there already.
        decks::add_card(c, &deck, &decks::Slot::new(Board::Commander, card_id(0)), 1).unwrap();
        decks::add_card(c, &deck, &decks::Slot::new(Board::Sideboard, card_id(0)), 1).unwrap();
        decks::add_card(c, &deck, &decks::Slot::new(Board::Main, card_id(4)), 7).unwrap();
        decks::add_card(c, &deck, &decks::Slot::new(Board::Sideboard, card_id(2)), 1).unwrap();
    });
    ui.frame();
    let app = ui.app.clone();
    let types = ui
        .cx
        .update(|cx| app.read(cx).editor().unwrap().read(cx).types());
    // The sideboard doesn't count.
    assert_eq!(types, [("Creatures", 3), ("Lands", 7)]);
    assert!(ui.has("type-Creatures") && ui.has("type-Lands"));
    assert!(!ui.has("type-Battles"));
}

#[gpui_kit::test]
fn an_open_deck_deleted_elsewhere(cx: &mut TestAppContext) {
    let (mut ui, other, deck) = with_deck(cx);
    ui.in_editor(DeckEditor::rename);
    ui.press("secondary-a");
    ui.input("Better");
    other.edit(|c| decks::delete_deck(c, &deck).unwrap());
    ui.wait(62.);
    assert_eq!(ui.deck(), None);
    // There's nothing left to rename.
    assert!(!ui.has("deck-rename"));
    ui.press("enter");
    ui.wait(4.);
    assert_eq!(ui.deck(), None);
    assert_eq!(ui.notifications(), 0);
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
    ui.open_card(&card_id(0));
    ui.click("card-switch");
    let detail = ui.cx.update(|cx| app.read(cx).detail().unwrap());
    let scroll = ui
        .cx
        .update(|cx| detail.read(cx).reference_scroll().clone());
    scroll.set_offset(point(px(0.), px(-30.)));
    ui.frame();
    assert_eq!(scroll.offset().y, px(-30.));
    other.edit(two_cards);
    ui.wait(62.);
    assert_eq!(ui.cx.update(|cx| detail.read(cx).owned()), 2);
    assert_eq!(scroll.offset().y, px(-30.));
}

/// The shortcuts work whichever tab is open, whatever has the focus.
#[gpui_kit::test]
fn shortcuts_switch_tabs(cx: &mut TestAppContext) {
    let mut ui = open(cx, Setup::default());
    let tabs = [
        ("secondary-1", Tab::Home),
        ("secondary-2", Tab::Search),
        ("secondary-3", Tab::Decks),
        ("secondary-4", Tab::Collection),
        ("secondary-5", Tab::Friends),
        ("secondary-6", Tab::Sets),
    ];
    let app = ui.app.clone();
    let mut failed = Vec::new();
    for (i, _) in tabs.iter().enumerate() {
        for (key, tab) in tabs {
            ui.click_id(("tabs", i));
            ui.press(key);
            if ui.cx.update(|cx| app.read(cx).tab()) != tab {
                failed.push((tabs[i].1, key));
            }
        }
    }
    assert!(failed.is_empty(), "{failed:?}");
}

/// Outside macOS the shortcuts use Ctrl: the Windows key belongs to the system.
#[gpui_kit::test]
fn shortcuts_use_ctrl_on_windows(cx: &mut TestAppContext) {
    cx.set_platform_info(PlatformInfo {
        os: OperatingSystem::Windows,
        target: PlatformTarget::Native,
    });
    let mut ui = open(cx, Setup::default());
    let app = ui.app.clone();
    ui.press("ctrl-2");
    assert_eq!(ui.cx.update(|cx| app.read(cx).tab()), Tab::Search);
    ui.press("cmd-4");
    assert_eq!(ui.cx.update(|cx| app.read(cx).tab()), Tab::Search);
    ui.press("ctrl-,");
    assert_eq!(ui.cx.update(|cx| app.read(cx).tab()), Tab::Settings);
}

/// Right after launch nothing has been clicked yet.
#[gpui_kit::test]
fn shortcuts_work_at_launch(cx: &mut TestAppContext) {
    let mut ui = open(cx, Setup::default());
    let app = ui.app.clone();
    assert_eq!(ui.cx.update(|cx| app.read(cx).tab()), Tab::Decks);
    ui.press("secondary-4");
    assert_eq!(ui.cx.update(|cx| app.read(cx).tab()), Tab::Collection);
}

/// The box being typed in goes away with the page it was on.
#[gpui_kit::test]
fn shortcuts_survive_losing_the_focus(cx: &mut TestAppContext) {
    let mut ui = open(cx, Setup::default());
    let app = ui.app.clone();
    let deck = ui.db(|c| decks::create_deck(c, "Burn", None).unwrap().id);
    ui.open_deck(&deck);
    ui.in_editor(|e, window, cx| e.search_box().update(cx, |i, cx| i.focus(window, cx)));
    ui.click("deck-back");
    assert!(ui.cx.update(|cx| app.read(cx).editor()).is_none());
    ui.press("secondary-4");
    assert_eq!(ui.cx.update(|cx| app.read(cx).tab()), Tab::Collection);
}

/// They leave the tabs alone while a dialog is open, and work again after.
#[gpui_kit::test]
fn shortcuts_wait_for_dialogs(cx: &mut TestAppContext) {
    let mut ui = open(cx, Setup::default());
    let app = ui.app.clone();
    ui.open_account();
    ui.press("secondary-4");
    assert_eq!(ui.cx.update(|cx| app.read(cx).tab()), Tab::Decks);
    ui.press("escape");
    ui.press("secondary-4");
    assert_eq!(ui.cx.update(|cx| app.read(cx).tab()), Tab::Collection);
}

/// The button must stay at the window's right edge, next to the search box.
#[gpui_kit::test]
fn the_button_fits_the_smallest_window(cx: &mut TestAppContext) {
    let mut ui = open(cx, Setup::default());
    for tab in 0..6usize {
        ui.click_id(("tabs", tab));
        for width in [app::MIN_WINDOW_WIDTH, 1280.] {
            ui.resize(width, 480.);
            let (bounds, first, last) = ui
                .window
                .update(ui.cx, |_, window, _| {
                    (
                        window.find("account").bounds(),
                        window.find(("tabs", 0usize)).bounds(),
                        window.find(("tabs", 5usize)).bounds(),
                    )
                })
                .unwrap();
            assert!(bounds.right() <= px(width - 8.), "{bounds:?}");
            assert!(bounds.left() > px(width - 60.), "{bounds:?}");
            // The switcher stays within its side of the bar. Text is wider
            // here than in the app's typeface, by this much for all labels.
            let wider = 33.;
            assert!(
                last.right() <= first.left() + px(app::TITLE_BAR_SIDE + wider),
                "{first:?} {last:?}"
            );
        }
    }
}

/// Windows would take a press in the area that drags the window for itself.
/// Here, dragging the window panics as the test platform can't.
#[gpui_kit::test]
fn the_tabs_do_not_drag_the_window(cx: &mut TestAppContext) {
    let mut ui = open(cx, Setup::default());
    let tab = ui.bounds(("tabs", 1usize));
    // Between two tabs, as the tabs themselves ignore drags anyway.
    let gap = point(tab.left() - px(1.), tab.center().y);
    let mut cx = VisualTestContext::from_window(ui.window, ui.cx);
    cx.simulate_mouse_down(gap, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(
        point(gap.x, gap.y + px(3.)),
        MouseButton::Left,
        Modifiers::default(),
    );
}

#[gpui_kit::test]
fn exporting_the_account(cx: &mut TestAppContext) {
    let mut ui = signed_in(cx);
    ui.open_account();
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
    ui.open_account();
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
    ui.sees("Email address");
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

// ---------------------------------------------------------------------------
// Friends

#[gpui_kit::test]
fn friends_need_an_account(cx: &mut TestAppContext) {
    let mut ui = open(cx, Setup::default());
    ui.friends_tab();
    ui.sees("Friends need an account");
    ui.wait(100.);
    ui.click("friends-sign-in");
    ui.sees("Email address");
    ui.press("escape");
    ui.sees("Friends need an account");
    ui.wait(1000.);
    assert_eq!(ui.fake.take(), [""; 0]);
    assert_eq!(ui.fake.take_social(), [""; 0]);
}

#[gpui_kit::test]
fn friends_without_a_server_say_so(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            no_server: true,
            ..Setup::default()
        },
    );
    ui.friends_tab();
    ui.sees("started without an account server");
    assert!(!ui.has("friends-sign-in"));
}

#[gpui_kit::test]
fn friends_are_fetched_after_every_sync(cx: &mut TestAppContext) {
    let mut ui = signed_in(cx);
    assert_eq!(ui.fake.take_social(), ["social"], "after the first sync");
    ui.wait(51.);
    assert_eq!(ui.fake.take(), ["sync"]);
    assert_eq!(ui.fake.take_social(), ["social"]);
    ui.friends_tab();
    assert_eq!(ui.fake.take_social(), ["social"], "opening the tab");
    assert_eq!(ui.fake.take(), [""; 0]);
}

#[gpui_kit::test]
fn the_friends_tab_leads_to_a_username(cx: &mut TestAppContext) {
    let mut ui = unconfirmed(cx, None);
    ui.friends_tab();
    ui.sees("Pick a username");
    ui.input("alex_1");
    ui.press("enter");
    ui.sees("alex_1");
    ui.sees("Friends (0)");
}

#[gpui_kit::test]
fn changing_the_username(cx: &mut TestAppContext) {
    let mut ui = signed_in(cx);
    ui.fake.person("taken");
    ui.friends_tab();
    ui.sees("myname");
    assert!(ui.has("friends-visibility"));
    ui.sees("Your collection and groups are private");
    ui.fake.take_social();
    ui.click("friends-change-username");
    ui.type_into(FriendsView::username_box, "no way!");
    ui.sees("Usernames are 3 to 20 letters, digits or _, starting with a letter");
    assert_eq!(ui.fake.take_social(), [""; 0], "checked here first");
    ui.type_into(FriendsView::username_box, "Taken");
    ui.sees("That username is taken");
    assert_eq!(ui.fake.take_social(), ["profile"]);
    ui.type_into(FriendsView::username_box, " Alex_1 ");
    assert_eq!(ui.fake.take_social(), ["profile", "social"]);
    ui.sees("alex_1");
    ui.sees_no("myname");

    // And again.
    ui.click("friends-change-username");
    ui.type_into(FriendsView::username_box, "taken");
    ui.sees("That username is taken");
    ui.type_into(FriendsView::username_box, "alex_2");
    ui.sees("alex_2");
    ui.sees_no("alex_1");

    // Sharing the collection.
    ui.click("friends-visibility");
    ui.sees("Every friend can see your cards");
    let visibility = ui
        .fake
        .state
        .lock()
        .unwrap()
        .world
        .profile
        .collection_visibility;
    assert_eq!(visibility, Visibility::Friends);
}

/// Signed in with a username, on the Friends tab.
fn with_username(cx: &mut TestAppContext, setup: impl FnOnce(&Fake)) -> Ui<'_> {
    let mut ui = signed_in(cx);
    ui.fake
        .world(|w| w.profile.username = Some("myname".into()));
    setup(&ui.fake);
    ui.friends_tab();
    ui.fake.take_social();
    ui
}

#[gpui_kit::test]
fn requests_update_the_lists(cx: &mut TestAppContext) {
    let mut bob = String::new();
    let mut ui = with_username(cx, |fake| {
        bob = fake.person("bob");
        fake.world(|w| w.incoming.push(bob.clone()));
        fake.person("carol");
    });
    ui.sees("Friend requests (1)");
    ui.sees("Friends (0)");
    ui.click(&format!("accept-{bob}"));
    assert_eq!(
        ui.fake.take_social(),
        [format!("accept {bob}"), "social".into()]
    );
    ui.sees_no("Friend requests");
    ui.sees("Friends (1)");
    ui.sees("Collection is private");

    ui.type_into(FriendsView::add_box, "Carol");
    ui.sees("Request sent to carol.");
    ui.sees("Sent requests");
    ui.type_into(FriendsView::add_box, "bob");
    ui.sees("You're already friends with bob.");
    ui.type_into(FriendsView::add_box, "dave");
    ui.sees("Nobody has the username dave.");
    ui.type_into(FriendsView::add_box, "MyName");
    ui.sees("That's your own username.");

    // Carol says yes on her side; the next sync brings it.
    ui.fake.world(|w| {
        let carol = w.outgoing.pop().unwrap();
        w.friends.push((carol, 0));
    });
    ui.wait(61.);
    ui.sees("Friends (2)");
    ui.sees_no("Sent requests");
}

#[gpui_kit::test]
fn cancelling_blocking_and_unblocking(cx: &mut TestAppContext) {
    let (mut bob, mut carol) = (String::new(), String::new());
    let mut ui = with_username(cx, |fake| {
        bob = fake.person("bob");
        carol = fake.person("carol");
        fake.world(|w| {
            w.incoming.push(bob.clone());
            w.outgoing.push(carol.clone());
        });
    });
    ui.click(&format!("cancel-{carol}"));
    ui.sees_no("carol");
    // Blocking asks first.
    ui.click(&format!("block-{bob}"));
    assert!(ui.has("ok"), "it asks first");
    assert_eq!(
        ui.fake.take_social(),
        [format!("delete request {carol}"), "social".into()]
    );
    ui.click("ok");
    assert_eq!(
        ui.fake.take_social(),
        [format!("block {bob}"), "social".into()]
    );
    ui.sees("Blocked (1)");
    ui.sees_no("bob");
    ui.click("friends-blocked-toggle");
    ui.sees("bob");
    ui.click(&format!("unblock-{bob}"));
    ui.sees_no("Blocked");
    ui.sees_no("bob");
}

#[gpui_kit::test]
fn a_failed_action_says_why_where_it_was_asked(cx: &mut TestAppContext) {
    let mut bob = String::new();
    let mut ui = with_username(cx, |fake| {
        bob = fake.person("bob");
        fake.world(|w| w.incoming.push(bob.clone()));
    });
    ui.fake.set(|s| s.offline = true);
    ui.click(&format!("accept-{bob}"));
    ui.sees("Can't reach the server");
    ui.sees("Friend requests (1)");
    assert!(!ui.has("ok"), "no dialog");
    ui.fake.set(|s| s.offline = false);
    ui.click(&format!("accept-{bob}"));
    ui.sees_no("Can't reach the server");
    ui.sees("Friends (1)");
}

/// Bob is a friend sharing 2 × Card A, 1 × Card B (another printing of it is
/// 1 more) and 3 × Card C.
fn with_bob(cx: &mut TestAppContext) -> (Ui<'_>, String) {
    let mut bob = String::new();
    let ui = with_username(cx, |fake| {
        bob = fake.befriend("bob");
        fake.shares("bob", &[(0, 2), (2, 1), (3, 1), (4, 3)]);
    });
    (ui, bob)
}

#[gpui_kit::test]
fn a_shared_collection_is_read_only(cx: &mut TestAppContext) {
    let (mut ui, bob) = with_bob(cx);
    ui.sees("Shares their collection · 7 copies");
    assert_eq!(ui.friend_cards(), None);
    ui.click(&format!("friend-{bob}"));
    ui.sees("bob's collection");
    ui.sees("3 cards · 7 copies");
    assert_eq!(
        ui.friend_cards().unwrap(),
        ["Card A", "Card B", "Card B", "Card C"]
    );
    assert!(!ui.has("collection-import"));
    assert!(!ui.has("collection-export"));
    assert!(!ui.has("collection-new-group"));
    assert!(!ui.has("friend-collection-group-all"));
    assert!(
        !ui.text().lines().any(|l| l == "+" || l == "−"),
        "no editing"
    );

    // The same filtering as the Collection tab.
    let view = ui.friends_view();
    ui.window
        .update(ui.cx, |_, window, cx| {
            let filter = view.read(cx).collection().unwrap().read(cx).filter_box();
            filter.update(cx, |i, cx| i.focus(window, cx));
        })
        .unwrap();
    ui.input("cn:4");
    ui.press("enter");
    let filter = ui.cx.update(|cx| {
        let c = view.read(cx).collection().unwrap();
        c.read(cx).filter_box().read(cx).value().to_string()
    });
    assert_eq!(filter, "cn:4");
    assert_eq!(ui.friend_cards().unwrap(), ["Card C"]);

    // The same layouts too, still without the editing. My own stays as it was.
    let pile = format!("{}/nonfoil/nm/en", card_id(4));
    for (layout, name) in [(1usize, "row"), (2, "tile"), (0, "entry")] {
        ui.click_id(("friend-collection-layout", layout));
        assert!(ui.has(&format!("friend-collection-{name}-{pile}")));
        for control in ["dec", "inc", "groups"] {
            assert!(!ui.has(&format!("entry-{control}-{pile}")), "{name}");
        }
    }
    assert_eq!(
        ui.db(|c| settings::get(c, "collection_layout").unwrap()),
        None
    );

    // An open card says who has it.
    ui.click(&format!("friend-collection-entry-{pile}"));
    assert_eq!(ui.owners(), [("bob".to_string(), 3)]);
    // Nothing went into my own collection.
    assert_eq!(ui.copies(), 0);
}

#[gpui_kit::test]
fn a_friends_groups_are_read_only_too(cx: &mut TestAppContext) {
    let (mut ui, bob) = with_bob(cx);
    ui.click(&format!("friend-{bob}"));
    assert!(!ui.has("friend-collection-groups"), "no groups, no strip");

    ui.fake
        .has_group("bob", "Trades", Kind::Owned, Some(&[(0, 1), (4, 2)]));
    // A printing he doesn't have.
    ui.fake
        .has_group("bob", "Wishlist", Kind::Wanted, Some(&[(5, 1)]));
    ui.wait(1000.);
    ui.leave_and_come_back();
    assert!(ui.has("friend-collection-group-all"));
    ui.click("friend-collection-group-Trades");
    ui.sees("bob · Trades");
    ui.sees("2 cards · 3 copies");
    assert_eq!(ui.friend_cards().unwrap(), ["Card A", "Card C"]);
    for id in [
        "collection-new-group",
        "collection-group-menu",
        "collection-import",
        "collection-export",
    ] {
        assert!(!ui.has(id), "{id}");
    }
    assert!(
        !ui.text().lines().any(|l| l == "+" || l.starts_with("of ")),
        "no editing"
    );
    ui.click("friend-collection-group-Wishlist");
    ui.sees("1 card · 1 copy");
    assert_eq!(ui.friend_cards().unwrap(), ["Card C"]);
    // They aren't mine.
    ui.collection_tab();
    assert_eq!(ui.groups(), []);
    ui.friends_tab();

    // Bob deletes the group shown: back to his collection.
    ui.fake.has_group("bob", "Wishlist", Kind::Wanted, None);
    ui.wait(1000.);
    ui.leave_and_come_back();
    ui.sees("bob's collection");
    assert_eq!(
        ui.friend_cards().unwrap(),
        ["Card A", "Card B", "Card B", "Card C"]
    );
    assert!(!ui.has("friend-collection-group-Wishlist"));
    assert!(ui.has("friend-collection-group-Trades"));
}

#[gpui_kit::test]
fn unsharing_and_unfriending_take_it_away(cx: &mut TestAppContext) {
    let (mut ui, bob) = with_bob(cx);
    ui.click(&format!("friend-{bob}"));
    assert_eq!(ui.friend_cards().unwrap().len(), 4);
    ui.fake
        .world(|w| w.named("bob").visibility = Visibility::Private);
    ui.wait(61.);
    ui.sees("bob keeps their collection private");
    assert_eq!(ui.friend_cards(), None);
    assert!(ui.db(|c| friends::owners(c, &oracle_of(0)).unwrap().is_empty()));

    ui.fake.shares("bob", &[(0, 1)]);
    ui.wait(61.);
    assert_eq!(ui.friend_cards().unwrap().len(), 4);

    // Removing him asks first.
    let view = ui.friends_view();
    let id = bob.clone();
    ui.window
        .update(ui.cx, |_, window, cx| {
            view.update(cx, |v, cx| v.remove_friend(&id, "bob", window, cx))
        })
        .unwrap();
    ui.frame();
    assert!(ui.has("ok"), "it asks first");
    ui.click("ok");
    ui.sees("Friends (0)");
    ui.sees("No friends yet");
    assert_eq!(ui.friend_cards(), None);
    assert!(ui.db(|c| friends::collection_stats(c, &bob).unwrap().copies == 0));
}

#[gpui_kit::test]
fn card_detail_shows_friends_who_have_it(cx: &mut TestAppContext) {
    let (mut ui, _) = with_bob(cx);
    ui.fake.befriend("ann");
    ui.fake.shares("ann", &[(3, 1)]);
    ui.open_card(&card_id(2));
    ui.click("card-switch");
    assert_eq!(ui.owners(), [("bob".to_string(), 2)]);
    ui.sees("Friends who have it");
    // Ann's copy comes with the next sync.
    ui.wait(61.);
    assert_eq!(
        ui.owners(),
        [("bob".to_string(), 2), ("ann".to_string(), 1)]
    );
    ui.fake
        .world(|w| w.named("bob").visibility = Visibility::Private);
    ui.wait(61.);
    assert_eq!(ui.owners(), [("ann".to_string(), 1)]);
    // Nobody has Card C now.
    ui.open_card(&card_id(4));
    assert_eq!(ui.owners(), []);
    ui.sees_no("Friends who have it");
}

#[gpui_kit::test]
fn owners_are_never_those_of_another_card(cx: &mut TestAppContext) {
    let (mut ui, _) = with_bob(cx);
    ui.open_card(&card_id(0));
    assert_eq!(ui.owners(), [("bob".to_string(), 2)]);
    let app = ui.app.clone();
    let detail = ui
        .window
        .update(ui.cx, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.open_card(&card_id(4), None, None, window, cx)
            });
            app.read(cx).detail().unwrap()
        })
        .unwrap();
    // Look after every step until both are there.
    let mut waited = false;
    while ui.cx.executor().tick() {
        let (new, owners) = ui.cx.update(|cx| {
            let detail = detail.read(cx);
            (detail.shown() == Some(&card_id(4)), detail.owners())
        });
        if new && owners != [("bob".to_string(), 3)] {
            assert_eq!(owners, []);
            waited = true;
        }
    }
    assert!(waited, "the card is there before its owners");
    assert_eq!(ui.owners(), [("bob".to_string(), 3)]);
}

#[gpui_kit::test]
fn a_friends_new_username_shows_everywhere(cx: &mut TestAppContext) {
    let (mut ui, bob) = with_bob(cx);
    ui.click(&format!("friend-{bob}"));
    ui.sees("bob's collection");
    ui.fake.world(|w| w.named("bob").username = "robert".into());
    ui.wait(61.);
    ui.sees("robert's collection");
    ui.sees_no("bob");
}

#[gpui_kit::test]
fn a_sign_out_that_fails_is_tried_again(cx: &mut TestAppContext) {
    let mut ui = with_username(cx, |_| {});
    ui.fake.take();
    ui.db(|c| c.pragma_update(None, "query_only", true).unwrap());
    ui.fake
        .set(|s| s.world.refuse = Some(ErrorCode::Unauthorized));
    ui.click_id(("tabs", 2usize));
    ui.friends_tab();
    assert_eq!(ui.fake.take_social(), ["social"]);
    // Still signed in here, and it says what went wrong.
    assert!(ui.signed_in());
    ui.sees("attempt to write a readonly database");
    ui.db(|c| c.pragma_update(None, "query_only", false).unwrap());
    ui.wait(61.);
    assert_eq!(ui.fake.take(), ["sync"]);
    assert!(!ui.signed_in());
    ui.sees("This device was signed out of your account.");
}

#[gpui_kit::test]
fn signing_out_clears_friends(cx: &mut TestAppContext) {
    let (mut ui, bob) = with_bob(cx);
    ui.click(&format!("friend-{bob}"));
    ui.open_account();
    ui.click("account-sign-out");
    ui.press("escape");
    ui.wait(1.);
    assert!(!ui.signed_in());
    ui.friends_tab();
    ui.sees("Friends need an account");
    ui.sees_no("bob");
    assert_eq!(ui.friend_cards(), None);
    ui.open_card(&card_id(0));
    assert_eq!(ui.owners(), []);
    assert!(ui.db(|c| friends::snapshot(c).unwrap()).is_none());
    ui.fake.take_social();
    ui.wait(500.);
    assert_eq!(ui.fake.take_social(), [""; 0]);
}

#[gpui_kit::test]
fn a_failing_refresh_keeps_what_was_there(cx: &mut TestAppContext) {
    let (mut ui, bob) = with_bob(cx);
    ui.click(&format!("friend-{bob}"));
    ui.fake.set(|s| s.offline = true);
    ui.wait(61.);
    ui.sees("Offline. Last updated just now.");
    ui.sees("bob");
    assert_eq!(ui.friend_cards().unwrap().len(), 4);
    ui.fake.set(|s| {
        s.offline = false;
        s.world.refuse = Some(ErrorCode::Internal);
    });
    ui.wait(61.);
    ui.sees("The server had a problem; try again later. Last updated");
    assert!(!ui.has("ok"), "no dialog");
    ui.fake.set(|s| s.world.refuse = None);
    ui.wait(61.);
    ui.sees_no("Last updated");
    assert_eq!(ui.friend_cards().unwrap().len(), 4);
}

#[gpui_kit::test]
fn friends_show_offline_from_the_last_time(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            signed_in: true,
            world: Some(|fake| {
                fake.world(|w| w.profile.username = Some("myname".into()));
                fake.befriend("bob");
                fake.shares("bob", &[(0, 2)]);
            }),
            cached_friends: true,
            offline: true,
            ..Setup::default()
        },
    );
    assert_eq!(ui.fake.take(), ["sync"]);
    ui.friends_tab();
    ui.sees("Friends (1)");
    ui.sees("Shares their collection · 2 copies");
    ui.sees("Offline. Last updated just now.");
    let bob = ui.fake.state.lock().unwrap().world.people[0].id.clone();
    ui.click(&format!("friend-{bob}"));
    assert_eq!(ui.friend_cards().unwrap(), ["Card A"]);
}

#[gpui_kit::test]
fn a_signed_out_device_stops_asking(cx: &mut TestAppContext) {
    let mut ui = with_username(cx, |_| {});
    ui.fake
        .set(|s| s.world.refuse = Some(ErrorCode::Unauthorized));
    ui.friends_tab();
    assert_eq!(ui.fake.take_social(), ["social"]);
    assert!(!ui.signed_in());
    ui.sees("This device was signed out of your account.");
    ui.wait(1000.);
    assert_eq!(ui.fake.take(), [""; 0]);
    assert_eq!(ui.fake.take_social(), [""; 0]);
}

// ---------------------------------------------------------------------------
// Groups

impl Ui<'_> {
    /// Open the Collection tab with the switcher.
    fn collection_tab(&mut self) {
        self.click_id(("tabs", 3usize));
    }

    /// What the Collection tab shows: the group, if any, and the cards.
    fn shown(&mut self) -> (Option<String>, Vec<String>) {
        self.frame();
        let app = self.app.clone();
        self.cx.update(|cx| {
            let view = app.read(cx).collection();
            let view = view.read(cx);
            (view.shown_group(), view.names())
        })
    }

    /// The groups in the strip.
    fn groups(&mut self) -> Vec<(String, u32)> {
        self.frame();
        let app = self.app.clone();
        self.cx
            .update(|cx| app.read(cx).collection().read(cx).groups())
    }

    /// The groups the open card says the printing is in.
    fn in_groups(&mut self) -> Vec<(String, u32)> {
        self.frame();
        let app = self.app.clone();
        self.cx
            .update(|cx| app.read(cx).detail().unwrap().read(cx).in_groups())
    }

    fn group_id(&self, name: &str) -> String {
        self.db(|c| {
            let groups = groups::list(c).unwrap();
            let group = groups.into_iter().find(|g| g.group.name == name);
            group.unwrap().group.id
        })
    }

    fn show_group(&mut self, name: &str) {
        let id = self.group_id(name);
        self.click(&format!("collection-group-{id}"));
    }

    /// The row id of the only pile of a card: in a group, or the collection.
    fn row(&self, group: Option<&str>, card: usize) -> String {
        let opts = ListOptions {
            limit: 100,
            ..ListOptions::default()
        };
        let group = group.map(|g| self.group_id(g));
        let page = self.db(|c| match &group {
            Some(id) => groups::cards(c, id, &opts).unwrap(),
            None => collection::list(c, &opts).unwrap(),
        });
        let mut rows = (page.entries.into_iter()).filter(|e| e.card_id == card_id(card));
        let row = rows.next().unwrap();
        assert!(rows.next().is_none());
        row.id
    }

    /// Fill in the new group dialog.
    fn name_group(&mut self, name: &str, kind: Kind) {
        assert!(self.has("group-form-ok"));
        if kind == Kind::Wanted {
            self.click_id(("group-kind", 1usize));
        }
        self.input(name);
        self.click("group-form-ok");
    }

    fn new_group(&mut self, name: &str, kind: Kind) {
        self.click("collection-new-group");
        self.name_group(name, kind);
    }

    /// Import a list into what's shown.
    fn import(&mut self, list: &str) {
        self.click("collection-import");
        self.paste_list(list);
    }

    /// Fill in the open import dialog, and see it through.
    fn paste_list(&mut self, list: &str) {
        self.input(list);
        self.click("import-run");
        self.click("import-done");
    }

    fn filter(&mut self, query: &str) {
        let app = self.app.clone();
        let filter = (self.cx).update(|cx| app.read(cx).collection().read(cx).filter_box());
        (self.window)
            .update(self.cx, |_, window, cx| {
                filter.update(cx, |i, cx| {
                    i.set_value(query.to_string(), window, cx);
                    i.focus(window, cx);
                })
            })
            .unwrap();
        self.press("enter");
    }

    /// Open a card's menu, and pick the item `nth` of its categories, which are
    /// the item `at`.
    fn pick_category(&mut self, menu: &str, at: usize, nth: usize) {
        self.click(menu);
        for _ in 0..at {
            self.press("down");
        }
        // Which selects the first.
        self.press("right");
        for _ in 1..nth {
            self.press("down");
        }
        self.press("enter");
    }

    /// Open a menu, and pick the item `nth` of those that can be.
    fn pick(&mut self, menu: &str, nth: usize) {
        self.click(menu);
        for _ in 0..nth {
            self.press("down");
        }
        self.press("enter");
    }
}

fn named(groups: &[(&str, u32)]) -> Vec<(String, u32)> {
    groups.iter().map(|(g, n)| (g.to_string(), *n)).collect()
}

/// Four of Card A and one of Card B.
fn some_cards(conn: &Connection) {
    add_cards(conn, 4);
    collection::add(conn, &Slot::new(card_id(2)), 1).unwrap();
}

#[gpui_kit::test]
fn groups_hold_cards_of_the_collection(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            data: Some(some_cards),
            ..Setup::default()
        },
    );
    ui.collection_tab();
    ui.new_group("Trade binder", Kind::Owned);
    assert_eq!(ui.shown(), (Some("Trade binder".into()), vec![]));
    ui.sees("“Trade binder” is empty");
    assert!(!ui.has("collection-add-all"), "there's nothing to add");

    // A row's menu puts the whole pile in, and doesn't open the card.
    ui.click("collection-group-all");
    assert_eq!(ui.shown().1, ["Card A", "Card B"]);
    let menu = format!("entry-groups-{}", ui.row(None, 0));
    ui.pick(&menu, 1);
    assert_eq!(ui.groups(), named(&[("Trade binder", 4)]));
    assert_eq!(ui.card(), None);

    // − and + change the group and not the collection, up to what's there.
    ui.show_group("Trade binder");
    assert_eq!(
        ui.shown(),
        (Some("Trade binder".into()), vec!["Card A".to_string()])
    );
    ui.sees("1 card · 4 copies");
    ui.sees("of 4");
    let row = ui.row(Some("Trade binder"), 0);
    ui.click(&format!("entry-inc-{row}"));
    assert_eq!(ui.groups(), named(&[("Trade binder", 4)]));
    ui.click(&format!("entry-dec-{row}"));
    ui.click(&format!("entry-dec-{row}"));
    ui.click(&format!("entry-inc-{row}"));
    assert_eq!(ui.groups(), named(&[("Trade binder", 3)]));
    assert_eq!(ui.copies(), 5);

    // Copies that leave the collection leave the group.
    ui.click("collection-group-all");
    let row = ui.row(None, 0);
    ui.click(&format!("entry-dec-{row}"));
    ui.click(&format!("entry-dec-{row}"));
    assert_eq!(ui.groups(), named(&[("Trade binder", 2)]));

    // The menu takes them out again; its last item makes another group.
    let menu = format!("entry-groups-{row}");
    ui.pick(&menu, 1);
    assert_eq!(ui.groups(), named(&[("Trade binder", 0)]));
    assert_eq!(ui.copies(), 3);
    ui.pick(&menu, 2);
    ui.name_group("Selling", Kind::Owned);
    assert_eq!(ui.groups(), named(&[("Selling", 2), ("Trade binder", 0)]));
    assert_eq!(ui.shown().0, None);
    // One for wanted cards gets a copy, as it would from the menu.
    ui.pick(&menu, 3);
    ui.name_group("Wishlist", Kind::Wanted);
    assert_eq!(
        ui.groups(),
        named(&[("Selling", 2), ("Trade binder", 0), ("Wishlist", 1)])
    );
}

#[gpui_kit::test]
fn hovering_a_pile_shows_its_card(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            data: Some(some_cards),
            ..Setup::default()
        },
    );
    ui.collection_tab();
    let piles = [0, 2].map(|card| ui.row(None, card));
    ui.frame();
    assert!(!ui.has("card-preview"));
    // As a list, and as a table.
    for (layout, row) in ["collection-entry", "collection-row"].iter().enumerate() {
        ui.click_id(("collection-layout", layout));
        for (width, height) in [(app::MIN_WINDOW_WIDTH, 480.), (1280., 860.), (2000., 860.)] {
            ui.resize(width, height);
            for pile in &piles {
                ui.hover(&format!("{row}-{pile}"));
                let row = ui.bounds(SharedString::from(format!("{row}-{pile}")));
                let preview = ui.bounds("card-preview");
                // Clear of the buttons and of the start of the name, or
                // beside the row without room for that.
                let inside = preview.left() >= row.left() + px(200.)
                    && preview.right() <= row.right() - px(64.);
                assert!(
                    inside || preview.left() >= row.right(),
                    "{width}: {row:?} {preview:?}"
                );
                assert!(preview.right() <= px(width), "{preview:?}");
                assert!(
                    preview.top() >= px(0.) && preview.bottom() <= px(height),
                    "{preview:?}"
                );
            }
        }
        ui.hover("collection-group-all");
        assert!(!ui.has("card-preview"));
    }

    // The rows move from under the pointer.
    ui.hover(&format!("collection-row-{}", piles[0]));
    assert!(ui.has("card-preview"));
    ui.window
        .update(ui.cx, |_, window, cx| {
            let delta = ScrollDelta::Pixels(point(px(0.), px(-20.)));
            window.scroll("collection-cards", delta, cx)
        })
        .unwrap();
    ui.frame();
    assert!(!ui.has("card-preview"));
}

#[gpui_kit::test]
fn a_collection_as_a_table_or_a_grid(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            data: Some(some_cards),
            ..Setup::default()
        },
    );
    ui.collection_tab();
    let pile = ui.row(None, 0);
    let [entry, row, tile] =
        ["entry", "row", "tile"].map(|name| format!("collection-{name}-{pile}"));
    let saved = |ui: &Ui| ui.db(|c| settings::get(c, "collection_layout").unwrap());
    ui.frame();
    assert!(ui.has(&entry) && !ui.has(&row) && !ui.has(&tile));
    assert_eq!(saved(&ui), None);

    // Both have the list's controls, and open the card.
    for (layout, id) in [(1usize, &row), (2, &tile)] {
        ui.click_id(("collection-layout", layout));
        assert!(ui.has(id) && !ui.has(&entry));
        ui.click(&format!("entry-inc-{pile}"));
        assert_eq!(ui.copies(), 6);
        ui.click(&format!("entry-dec-{pile}"));
        assert_eq!(ui.copies(), 5);
        assert!(ui.has(&format!("entry-groups-{pile}")));
        assert_eq!(ui.card(), None);
        ui.click(id);
        assert_eq!(ui.card(), Some(card_id(0)));
        ui.click("close-detail");
    }
    assert_eq!(saved(&ui).as_deref(), Some("grid"));
    ui.hover(&tile);
    assert!(!ui.has("card-preview"), "it's shown already");

    // What's under a tile isn't wider than it.
    for width in [app::MIN_WINDOW_WIDTH, 1280., 2000.] {
        ui.resize(width, 900.);
        let tile = ui.bounds(SharedString::from(tile.clone()));
        let groups = ui.bounds(SharedString::from(format!("entry-groups-{pile}")));
        assert!(groups.right() <= tile.right(), "{width}: {groups:?}");
        assert!(tile.right() <= px(width), "{width}: {tile:?}");
    }

    // The table's headers sort, those it has room for.
    ui.click_id(("collection-layout", 1usize));
    assert_eq!(ui.shown().1, ["Card A", "Card B"]);
    ui.click("collection-sort-Value");
    let by_value = ui.shown().1;
    ui.click("collection-sort-Name");
    assert_eq!(ui.shown().1, ["Card A", "Card B"]);
    assert_eq!(by_value.len(), 2);
    ui.resize(app::MIN_WINDOW_WIDTH, 900.);
    let row = ui.bounds(SharedString::from(row));
    let groups = ui.bounds(SharedString::from(format!("entry-groups-{pile}")));
    assert!(row.right() <= px(app::MIN_WINDOW_WIDTH));
    assert!(groups.right() <= row.right(), "{groups:?} {row:?}");
}

#[gpui_kit::test]
fn a_collection_opens_as_it_was_left(cx: &mut TestAppContext) {
    fn as_a_grid(conn: &Connection) {
        some_cards(conn);
        settings::set(conn, "collection_layout", "grid").unwrap();
    }
    let mut ui = open(
        cx,
        Setup {
            data: Some(as_a_grid),
            ..Setup::default()
        },
    );
    ui.collection_tab();
    let pile = ui.row(None, 0);
    assert!(ui.has(&format!("collection-tile-{pile}")));
    assert!(!ui.has(&format!("collection-entry-{pile}")));
}

#[gpui_kit::test]
fn a_wishlist_doesnt_need_the_cards(cx: &mut TestAppContext) {
    let mut ui = open(cx, Setup::default());
    ui.collection_tab();
    ui.new_group("Binder", Kind::Owned);
    ui.new_group("Wishlist", Kind::Wanted);
    ui.sees("add the cards you're after");

    // An open card adds a copy; one that isn't owned can't be in the
    // binder, so that item is skipped.
    ui.open_card(&card_id(4));
    assert_eq!(ui.in_groups(), []);
    ui.pick("add-to-group", 1);
    assert_eq!(ui.in_groups(), named(&[("Wishlist", 1)]));
    assert_eq!(
        ui.shown(),
        (Some("Wishlist".into()), vec!["Card C".to_string()])
    );
    assert_eq!(ui.copies(), 0);
    let key = format!("{}-nonfoil-nm-en", ui.group_id("Wishlist"));
    ui.click("card-switch");
    ui.click(&format!("group-inc-{key}"));
    assert_eq!(ui.groups(), named(&[("Binder", 0), ("Wishlist", 2)]));
    ui.click("card-switch");

    // Once owned, it can.
    ui.click("owned-add");
    ui.pick("add-to-group", 1);
    assert_eq!(ui.in_groups(), named(&[("Binder", 1), ("Wishlist", 2)]));
    // Removing the copy leaves the wishlist as it is.
    ui.click("owned-remove");
    assert_eq!(ui.in_groups(), named(&[("Wishlist", 2)]));
}

#[gpui_kit::test]
fn a_list_is_imported_into_a_group(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            data: Some(some_cards),
            ..Setup::default()
        },
    );
    ui.collection_tab();
    ui.new_group("Trade binder", Kind::Owned);
    // The copies there are: four of the six, and no Card C.
    ui.import("6 Card A\n1 Card C");
    assert_eq!(ui.groups(), named(&[("Trade binder", 4)]));
    assert_eq!(ui.copies(), 5);

    // New ones go in both.
    ui.click("collection-import");
    ui.click_id(("import-from", 1usize));
    ui.paste_list("1 Card C");
    assert_eq!(ui.groups(), named(&[("Trade binder", 5)]));
    assert_eq!(ui.copies(), 6);

    // A wishlist has no such choice, and leaves the collection alone.
    ui.new_group("Wishlist", Kind::Wanted);
    ui.import("3 Card B");
    assert_eq!(ui.groups(), named(&[("Trade binder", 5), ("Wishlist", 3)]));
    assert_eq!(ui.copies(), 6);
}

#[gpui_kit::test]
fn all_that_matches_goes_in_a_group_at_once(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            data: Some(some_cards),
            ..Setup::default()
        },
    );
    ui.collection_tab();
    // Into a new group, which doesn't take over from what's listed.
    ui.filter("\"card a\"");
    assert_eq!(ui.shown().1, ["Card A"]);
    ui.click("collection-add-all");
    ui.press("down");
    ui.press("enter");
    ui.name_group("Trade binder", Kind::Owned);
    assert_eq!(ui.groups(), named(&[("Trade binder", 4)]));
    assert_eq!(ui.shown(), (None, vec!["Card A".into()]));

    // The rest, without a filter, on top of what's there.
    ui.filter("");
    ui.pick("collection-add-all", 1);
    assert_eq!(ui.groups(), named(&[("Trade binder", 5)]));

    // From a group to another one: it isn't offered itself.
    ui.new_group("Wishlist", Kind::Wanted);
    ui.show_group("Trade binder");
    ui.pick("collection-add-all", 1);
    assert_eq!(ui.groups(), named(&[("Trade binder", 5), ("Wishlist", 2)]));
    assert_eq!(ui.copies(), 5);

    // The toolbar fits in the smallest window.
    ui.resize(app::MIN_WINDOW_WIDTH, 480.);
    let controls = [
        ui.bounds("collection-sort"),
        ui.bounds(("collection-layout", 0usize)),
        ui.bounds(("collection-layout", 2usize)),
        ui.bounds("collection-add-all"),
        ui.bounds("collection-prev"),
        ui.bounds("collection-next"),
    ];
    for (i, control) in controls.iter().enumerate() {
        assert!(
            control.right() <= px(app::MIN_WINDOW_WIDTH),
            "{i}: {control:?}"
        );
        for other in &controls[..i] {
            assert!(!control.intersects(other), "{control:?} {other:?}");
        }
    }
}

#[gpui_kit::test]
fn a_group_is_renamed_and_deleted(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            data: Some(|conn| {
                some_cards(conn);
                let group = groups::create(conn, "Selling", Kind::Owned).unwrap();
                groups::add(conn, &group.id, &Slot::new(card_id(0)), 2).unwrap();
            }),
            ..Setup::default()
        },
    );
    ui.collection_tab();
    ui.show_group("Selling");
    ui.pick("collection-group-menu", 1);
    assert!(ui.has("name-form-ok"));
    ui.input(" soon");
    ui.press("enter");
    assert_eq!(ui.shown().0.unwrap(), "Selling soon");

    // A filter that can't be read doesn't keep another group's cards shown.
    let app = ui.app.clone();
    let filter = (ui.cx).update(|cx| app.read(cx).collection().read(cx).filter_box());
    (ui.window)
        .update(ui.cx, |_, window, cx| {
            filter.update(cx, |i, cx| i.focus(window, cx))
        })
        .unwrap();
    ui.input("nope:");
    ui.press("enter");
    ui.click("collection-group-all");
    assert_eq!(ui.shown().1, ["Card A", "Card B"]);
    ui.show_group("Selling soon");

    ui.pick("collection-group-menu", 2);
    ui.press("enter");
    assert_eq!(ui.groups(), []);
    assert_eq!(ui.shown().0, None);
    assert_eq!(ui.shown().1, ["Card A", "Card B"]);
    assert_eq!(ui.copies(), 5);
}

#[gpui_kit::test]
fn groups_come_and_go_with_other_devices(cx: &mut TestAppContext) {
    let mut ui = signed_in(cx);
    ui.collection_tab();
    ui.new_group("Binder", Kind::Owned);
    ui.wait(4.);
    assert_eq!(ui.fake.take(), ["sync"]);

    let other = Other::new(&ui.fake);
    let id = ui.group_id("Binder");
    other.edit(|c| {
        add_cards(c, 2);
        groups::add(c, &id, &Slot::new(card_id(0)), 2).unwrap();
    });
    ui.wait(1000.);
    ui.leave_and_come_back();
    assert_eq!(
        ui.shown(),
        (Some("Binder".into()), vec!["Card A".to_string()])
    );

    // Deleted there while it's shown here: back to the collection.
    other.edit(|c| groups::delete(c, &id).unwrap());
    ui.wait(1000.);
    ui.leave_and_come_back();
    assert_eq!(ui.shown(), (None, vec!["Card A".to_string()]));
    assert_eq!(ui.groups(), []);
}

// ---------------------------------------------------------------------------
// Home

const NEWS: &str = "<rss><channel><item><title>Set revealed</title>
    <link>https://news.invalid/set</link>
    <pubDate>Mon, 21 Dec 2026 12:00:00 GMT</pubDate>
    <category>Magic: The Gathering</category></item></channel></rss>";

fn upcoming_set(conn: &Connection) {
    conn.execute(
        "INSERT INTO sets (code, name, set_type, released_at)
         VALUES ('soon', 'Soon', 'expansion', '2999-01-01')",
        [],
    )
    .unwrap();
}

impl Ui<'_> {
    fn home_tab(&mut self) {
        self.click_id(("tabs", 0usize));
    }

    fn tab(&mut self) -> Tab {
        let app = self.app.clone();
        self.cx.update(|cx| app.read(cx).tab())
    }
}

#[gpui_kit::test]
fn home_opens_what_it_shows(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            catalog: Some(upcoming_set),
            data: Some(two_cards),
            ..Setup::default()
        },
    );
    ui.home_tab();
    ui.sees("No decks yet.");
    let decks: Vec<String> = ui.db(|c| {
        (0..9)
            .map(|i| {
                decks::create_deck(c, &format!("Deck {i}"), None)
                    .unwrap()
                    .id
            })
            .collect()
    });
    // Shows up without leaving the page.
    ui.edit(|_| ());
    ui.frame();
    assert!(ui.has(&format!("home-deck-{}", decks[8])));
    assert!(!ui.has(&format!("home-deck-{}", decks[0])));
    ui.click(&format!("home-deck-{}", decks[8]));
    assert_eq!(ui.tab(), Tab::Decks);
    assert_eq!(ui.deck(), Some(("Deck 8".into(), 0)));

    // To the list, not the deck that was open.
    ui.home_tab();
    ui.click("home-decks");
    assert_eq!(ui.tab(), Tab::Decks);
    assert!(!ui.has("deck-back"));

    ui.home_tab();
    ui.click("home-set-soon");
    assert_eq!(ui.tab(), Tab::Sets);
    ui.click("set-back");
    assert!(!ui.has("set-back"));

    ui.home_tab();
    ui.click("home-collection");
    assert_eq!(ui.tab(), Tab::Collection);
}

/// The first card is from a drop of its own.
fn a_drop(conn: &Connection) {
    conn.execute(
        "INSERT INTO card_drops (card_id, name) VALUES (?1, 'Dune: Spice')",
        [card_id(0)],
    )
    .unwrap();
}

#[gpui_kit::test]
fn secret_lair_drops_are_on_the_sets_tab(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            catalog: Some(a_drop),
            ..Setup::default()
        },
    );
    ui.click_id(("tabs", Tab::Sets as usize));
    ui.click("drop-Dune: Spice");
    assert!(ui.has("set-back"));
    // Only its own card.
    assert!(ui.has(&format!("card-{}", card_id(0))));
    assert!(!ui.has(&format!("card-{}", card_id(1))));
    ui.click("set-back");
    assert!(ui.has("drop-Dune: Spice"));
}

#[gpui_kit::test]
fn secret_lair_drops_can_be_switched_off(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            catalog: Some(|conn| {
                a_drop(conn);
                upcoming_set(conn);
            }),
            ..Setup::default()
        },
    );
    ui.click_id(("tabs", Tab::Sets as usize));
    assert!(ui.has("set-soon") && ui.has("drop-Dune: Spice"));
    ui.click("sets-drops");
    assert!(ui.has("set-soon") && !ui.has("drop-Dune: Spice"));
    assert_eq!(ui.saved("sets_drops").as_deref(), Some("off"));

    // Says so when that's why nothing is found.
    ui.home_tab();
    ui.click_id(("tabs", Tab::Sets as usize));
    ui.input("dune");
    ui.sees("switched off");
    ui.click("sets-drops");
    assert!(ui.has("drop-Dune: Spice"));
    assert_eq!(ui.saved("sets_drops").as_deref(), Some("on"));
}

#[gpui_kit::test]
fn drops_stay_switched_off_the_next_time(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            catalog: Some(a_drop),
            data: Some(|conn| settings::set(conn, "sets_drops", "off").unwrap()),
            ..Setup::default()
        },
    );
    ui.click_id(("tabs", Tab::Sets as usize));
    assert!(ui.has("sets-drops") && !ui.has("drop-Dune: Spice"));
}

#[gpui_kit::test]
fn a_set_has_a_total_price(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            catalog: Some(|conn| {
                a_drop(conn);
                two_currencies(conn);
                conn.execute(
                    "INSERT INTO card_drops (card_id, name)
                     VALUES (?1, 'Dune: Spice'), (?2, 'Dune: Spice'), (?2, 'No price')",
                    [card_id(1), card_id(2)],
                )
                .unwrap();
            }),
            ..Setup::default()
        },
    );
    ui.click_id(("tabs", Tab::Sets as usize));
    ui.click("drop-Dune: Spice");
    ui.sees("$8.00");
    ui.sees_no("One of each card");
    ui.hover("set-price");
    ui.wait(2.);
    ui.sees("One of each card");
    ui.sees("1 card has no known price");

    // On the page that's open already.
    ui.click("settings-button");
    ui.click_id(("settings-marketplace", 1usize));
    ui.click_id(("tabs", Tab::Sets as usize));
    ui.sees("€7.00");
    ui.sees_no("$8.00");

    // Nothing rather than zero.
    ui.click("set-back");
    ui.click("drop-No price");
    assert!(ui.has("set-back") && !ui.has("set-price"));
}

/// Canceling leaves everything as it was.
#[gpui_kit::test]
fn a_new_deck_from_home(cx: &mut TestAppContext) {
    let mut ui = open(cx, Setup::default());
    ui.home_tab();
    ui.click("home-new-deck");
    ui.press("escape");
    ui.wait(1.);
    assert_eq!(ui.tab(), Tab::Home);
    ui.click("home-new-deck");
    ui.input("Burn");
    ui.press("enter");
    ui.wait(1.);
    assert_eq!(ui.tab(), Tab::Decks);
    assert_eq!(ui.deck(), Some(("Burn".into(), 0)));
}

#[gpui_kit::test]
fn home_asks_for_news_when_looked_at(cx: &mut TestAppContext) {
    let mut ui = open(cx, Setup::default());
    let asked = |ui: &mut Ui| {
        let mut asked = Vec::new();
        ui.fake.set(|s| asked = std::mem::take(&mut s.news_asked));
        asked.sort();
        asked
    };
    let mut everyone: Vec<_> = news::SOURCES.iter().map(|s| s.name).collect();
    everyone.sort();

    assert_eq!(asked(&mut ui), [""; 0]);
    ui.home_tab();
    assert_eq!(asked(&mut ui), everyone);
    ui.sees("Couldn't get the news.");
    // Not again right away, unless told to.
    ui.leave_and_come_back();
    assert_eq!(asked(&mut ui), [""; 0]);
    ui.fake.set(|s| s.news = Some(NEWS.into()));
    ui.click("home-refresh-news");
    assert_eq!(asked(&mut ui), everyone);
    ui.sees_no("Couldn't get the news.");
    ui.click_id(("home-story", 0usize));
    assert_eq!(
        ui.cx.opened_url().as_deref(),
        Some("https://news.invalid/set")
    );

    // What was there stays when a check fails.
    ui.fake.set(|s| s.news = None);
    ui.click("home-refresh-news");
    ui.sees("Couldn't check for news");
    assert!(
        ui.window
            .update(ui.cx, |_, window, _| {
                window.try_find(("home-story", 0usize)).is_some()
            })
            .unwrap()
    );
    asked(&mut ui);
    ui.click_id(("tabs", 1usize));
    ui.home_tab();
    ui.leave_and_come_back();
    assert_eq!(asked(&mut ui), [""; 0]);
}

#[gpui_kit::test]
fn home_shows_friend_requests(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            signed_in: true,
            world: Some(|fake| {
                let bob = fake.person("bob");
                fake.world(|w| w.incoming.push(bob));
            }),
            ..Setup::default()
        },
    );
    ui.home_tab();
    ui.click("home-friend-requests");
    assert_eq!(ui.tab(), Tab::Friends);
}

/// Nothing sticks out, however narrow the page.
#[gpui_kit::test]
fn home_fits_the_window(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            catalog: Some(upcoming_set),
            data: Some(two_cards),
            ..Setup::default()
        },
    );
    ui.fake.set(|s| s.news = Some(NEWS.into()));
    let deck = ui.db(|c| decks::create_deck(c, "Burn", None).unwrap().id);
    ui.home_tab();
    for width in [app::MIN_WINDOW_WIDTH, 1280., 2000.] {
        ui.resize(width, 900.);
        for id in [
            "home-set-soon",
            &format!("home-deck-{deck}"),
            "home-collection",
        ] {
            let id = SharedString::from(id.to_string());
            let bounds = ui
                .window
                .update(ui.cx, |_, window, _| window.find(id.clone()).bounds())
                .unwrap();
            assert!(
                bounds.left() >= px(0.) && bounds.right() <= px(width),
                "{id} at {width}: {bounds:?}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Open card

impl Ui<'_> {
    /// Whether the button `id` of the open card can be clicked. `None` if it
    /// isn't there.
    fn enabled(&mut self, id: &'static str) -> Option<bool> {
        self.frame();
        self.window
            .update(self.cx, |_, window, _| {
                Some(window.try_find(id)?.disabled() != Some(true))
            })
            .unwrap()
    }

    fn focused(&mut self, id: &'static str) -> bool {
        self.window
            .update(self.cx, |_, window, _| {
                window.find(id).focused() == Some(true)
            })
            .unwrap()
    }

    /// Where `id` is, if it's drawn.
    fn find_bounds(&mut self, id: &str) -> Option<Bounds<Pixels>> {
        let id = SharedString::from(id.to_string());
        self.window
            .update(self.cx, |_, window, _| Some(window.try_find(id)?.bounds()))
            .unwrap()
    }

    fn scroll(&mut self, id: &'static str, delta: ScrollDelta) {
        self.window
            .update(self.cx, |_, window, cx| window.scroll(id, delta, cx))
            .unwrap();
        self.frame();
    }

    /// Fingers on a trackpad, over the image.
    fn swipe(&mut self, delta: ScrollDelta, touch_phase: TouchPhase) {
        let position = self.bounds("card-image").center();
        let event = ScrollEvent {
            position,
            delta,
            touch_phase,
            ..ScrollEvent::default()
        };
        self.window
            .update(self.cx, |_, window, cx| {
                window.dispatch_event(PlatformInput::Scroll(event), cx);
            })
            .unwrap();
        self.frame();
    }

    /// Let time pass, without a frame.
    fn clock(&mut self, seconds: f32) {
        (self.cx.executor()).advance_clock(Duration::from_secs_f32(seconds));
    }

    /// How far the image is on its way to the next card.
    fn glide(&mut self) -> f32 {
        let app = self.app.clone();
        (self.cx).update(|cx| app.read(cx).detail().unwrap().read(cx).glided())
    }

    fn steps(&mut self) -> [Option<bool>; 2] {
        ["card-previous", "card-next"].map(|id| self.enabled(id))
    }

    fn click_beside_the_card(&mut self) {
        self.window
            .update(self.cx, |_, window, cx| {
                window.click_at("dialog-0", point(px(5.), px(300.)), cx)
            })
            .unwrap();
        self.frame();
    }

    fn has_focus(&mut self) -> Option<gpui_kit::FocusHandle> {
        self.window
            .update(self.cx, |_, window, cx| window.focused(cx))
            .unwrap()
    }
}

/// In the middle, with all of its buttons, down to the smallest window, and
/// always with whole pictures of the printings and page left to click on.
#[gpui_kit::test]
fn an_open_card_fits_the_window(cx: &mut TestAppContext) {
    let mut ui = with_printings(cx);
    ui.click(&format!("row-main-{}", card_id(0)));
    ui.sees("In Burn: 2");
    for (width, height, shown) in [
        (app::MIN_WINDOW_WIDTH, 480., 2),
        (app::MIN_WINDOW_WIDTH, 747., 4),
        (1280., 860., 5),
        (1512., 900., 5),
        (1728., 1045., 5),
        (2000., 1300., 5),
    ] {
        ui.resize(width, height);
        let at = format!("{width}x{height}");
        let (panel, slot) = (ui.bounds("card-panel"), ui.bounds("card-slot"));
        for part in [panel, slot] {
            let sides = (part.left(), px(width) - part.right());
            assert!((sides.0 - sides.1).abs() <= px(1.), "{at}: {sides:?}");
            assert!(sides.0 >= px(72.), "{at}: {sides:?}");
            assert!(part.top() >= px(24.), "{at}: {part:?}");
            assert!(part.bottom() <= px(height - 24.), "{at}: {part:?}");
        }
        assert!(panel.bottom() < slot.top(), "{at}: {panel:?} {slot:?}");

        // Side by side: the printings, the image, and what's known of it.
        let (list, image) = (ui.bounds("card-printings"), ui.bounds("card-image"));
        let (close, switch) = (ui.bounds("close-detail"), ui.bounds("card-switch"));
        assert!(list.right() <= image.left(), "{at}: {list:?} {image:?}");
        for part in [close, switch] {
            assert!(image.right() < part.left(), "{at}: {image:?} {part:?}");
            assert!(part.right() <= panel.right(), "{at}: {part:?}");
        }
        for part in [list, image, switch] {
            assert!(part.top() >= panel.top() && part.bottom() <= panel.bottom());
        }

        let mut whole = 0;
        for i in (0..2).chain(100..138) {
            if let Some(tile) = ui.find_bounds(&format!("printing-{}", card_id(i))) {
                let inside = tile.top() >= list.top() && tile.bottom() <= list.bottom();
                whole += usize::from(inside);
                // Those of the rows after are drawn, out of sight.
                assert!(
                    inside || tile.top() >= list.bottom() - px(1.),
                    "{at}: {tile:?}"
                );
            }
        }
        assert_eq!(whole, shown, "{at}");

        // Except in the lowest, all of the right column fits.
        if height > 480. {
            for id in ["owned-add", "add-to-deck", "add-to-group", "price-chart"] {
                if let Some(part) = ui.find_bounds(id) {
                    assert!(part.bottom() <= switch.top(), "{at}: {id} {part:?}");
                    assert!(
                        part.right() <= panel.right() - px(18.),
                        "{at}: {id} {part:?}"
                    );
                }
            }
        }
    }
}

/// The light on a foil goes where the pointer is and back again, over a few
/// frames, and then nothing is painted anymore.
#[gpui_kit::test]
fn the_light_on_a_foil_follows_the_pointer(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("scrollrack-foil-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("card.png");
    let card = RgbaImage::from_pixel(50, 70, Rgba([90, 120, 60, 255]));
    card.save(&path).unwrap();
    let still = Arc::new(RenderImage::new(vec![Frame::new(card)]));
    cx.update(gpui_kit::init);

    let source = (Arc::from(path), Foiling::Traditional);
    let (shine, cx) = cx.add_window_view(|_, cx| Shine::new(source, still, cx));
    let frames = |cx: &mut VisualTestContext, count: usize| {
        for _ in 0..count {
            cx.executor().advance_clock(Duration::from_millis(16));
            cx.update(|window, cx| window.render_frame(cx));
            cx.run_until_parked();
        }
        shine.read_with(cx, |shine, _| (shine.light(), shine.is_lit()))
    };
    let point_at = |cx: &mut VisualTestContext, x: f32, y: f32| {
        let card = cx.update(|window, _| window.find("card-foil").bounds());
        let at = card.origin + point(card.size.width * x, card.size.height * y);
        cx.simulate_mouse_move(at, None, Modifiers::default());
    };
    assert_eq!(frames(cx, 3), (Light::REST, false));

    point_at(cx, 0.75, 0.5);
    let (light, lit) = frames(cx, 4);
    assert!(Light::REST.x < light.x && light.x < 0.75, "{light:?}");
    assert!(lit);
    let (light, lit) = frames(cx, 100);
    assert!((light.x - 0.75).abs() < 0.01, "{light:?}");
    assert!((light.y - 0.5).abs() < 0.01, "{light:?}");
    assert!(lit);

    // Off the card.
    cx.simulate_mouse_move(point(px(-5.), px(-5.)), None, Modifiers::default());
    assert_eq!(frames(cx, 100), (Light::REST, false));

    // Turned off while the light is on its way.
    point_at(cx, 0.75, 0.5);
    assert!(frames(cx, 4).1);
    cx.update(|_, cx| cx.set_reduce_motion(true));
    assert_eq!(frames(cx, 1), (Light::REST, false));
    assert_eq!(frames(cx, 10), (Light::REST, false));
    point_at(cx, 0.75, 0.5);
    assert_eq!(frames(cx, 10), (Light::REST, false));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A notch of a wheel over the image is one card, and a trackpad moves it
/// along.
#[gpui_kit::test]
fn scrolling_over_the_image_goes_to_the_next_card(cx: &mut TestAppContext) {
    use TouchPhase::{Ended, Moved, Started};
    let (mut ui, _, deck) = with_deck(cx);
    ui.cx.update(|cx| cx.set_reduce_motion(false));
    mixed_deck(&mut ui, &deck);
    assert_eq!(from_top(&mut ui, "row"), [1, 2, 0, 4, 5, 3]);
    ui.click(&format!("row-main-{}", card_id(1)));
    ui.wait(1.);
    ui.sees("1 of 6");
    let lines = |y| ScrollDelta::Lines(point(0., y));
    let pixels = |x, y| ScrollDelta::Pixels(point(px(x), px(y)));

    // It takes a moment, and notches add up.
    ui.scroll("card-image", lines(-1.));
    assert_eq!((ui.card(), ui.glide()), (Some(card_id(1)), 0.));
    ui.wait(0.05);
    let on_its_way = ui.glide();
    assert!(on_its_way > 0. && on_its_way < 0.5, "{on_its_way}");
    ui.scroll("card-image", lines(-3.));
    ui.wait(1.);
    assert_eq!((ui.card(), ui.glide()), (Some(card_id(0)), 0.));
    ui.sees("3 of 6");
    ui.scroll("card-image", lines(1.));
    ui.wait(1.);
    assert_eq!(ui.card(), Some(card_id(2)));

    // Notches past the last card stop there.
    for _ in 0..3 {
        ui.scroll("card-image", lines(-1.));
    }
    ui.wait(1.);
    for _ in 0..3 {
        ui.scroll("card-image", lines(-1.));
    }
    ui.wait(1.);
    ui.wait(1.);
    assert_eq!((ui.card(), ui.glide()), (Some(card_id(3)), 0.));
    ui.sees("6 of 6");
    for _ in 0..3 {
        ui.press("up");
    }
    ui.press("up");
    assert_eq!(ui.card(), Some(card_id(2)));

    // Fingers move it exactly along, and the card changes halfway.
    let travel = ui.bounds("card-image").size.height.as_f32() + 16.;
    ui.swipe(pixels(0., 0.), Started);
    ui.swipe(pixels(0., -0.4 * travel), Moved);
    assert_eq!(ui.card(), Some(card_id(2)));
    assert!((ui.glide() - 0.4).abs() < 0.001);
    ui.swipe(pixels(0., -0.2 * travel), Moved);
    assert_eq!(ui.card(), Some(card_id(0)));
    assert!((ui.glide() + 0.4).abs() < 0.001);
    // It stays there until they let go, and then goes on.
    ui.wait(0.5);
    assert!((ui.glide() + 0.4).abs() < 0.001);
    ui.swipe(pixels(0., 0.), Ended);
    ui.wait(1.);
    assert_eq!((ui.card(), ui.glide()), (Some(card_id(0)), 0.));

    // Barely moved it goes back, as it does when it's brought back.
    for by in [&[-0.1][..], &[-0.6, 0.6]] {
        ui.swipe(pixels(0., 0.), Started);
        for by in by {
            ui.swipe(pixels(0., by * travel), Moved);
        }
        ui.wait(0.1);
        ui.swipe(pixels(0., 0.), Ended);
        ui.wait(1.);
        assert_eq!((ui.card(), ui.glide()), (Some(card_id(0)), 0.));
    }

    // A short flick is enough, and what the system adds to it isn't for the
    // cards after.
    ui.swipe(pixels(0., 0.), Started);
    for by in [10., 20., 20.] {
        ui.clock(0.016);
        ui.swipe(pixels(0., by), Moved);
    }
    ui.swipe(pixels(0., 0.), Ended);
    for by in [60., 200., 200., 200., 90., 4.] {
        ui.clock(0.016);
        ui.swipe(pixels(0., by), Moved);
    }
    ui.wait(1.);
    assert_eq!((ui.card(), ui.glide()), (Some(card_id(2)), 0.));

    // Where nothing tells when the fingers let go, a pause does.
    ui.swipe(pixels(0., 30.), Moved);
    ui.wait(0.2);
    ui.wait(1.);
    assert_eq!((ui.card(), ui.glide()), (Some(card_id(1)), 0.));

    // Before the first it only gives way. Sideways is nowhere, and elsewhere
    // scrolls.
    ui.swipe(pixels(0., 0.), Started);
    ui.swipe(pixels(0., 0.5 * travel), Moved);
    assert!((ui.glide() + 0.1).abs() < 0.001);
    ui.swipe(pixels(0., 0.), Ended);
    ui.wait(1.);
    assert_eq!((ui.card(), ui.glide()), (Some(card_id(1)), 0.));
    ui.scroll("card-image", pixels(-90., -20.));
    assert_eq!(ui.glide(), 0.);
    ui.wait(1.);
    ui.scroll("card-printings", pixels(0., -90.));
    ui.wait(1.);
    assert_eq!((ui.card(), ui.glide()), (Some(card_id(1)), 0.));

    // The keys don't wait for it, wherever it is.
    ui.scroll("card-image", lines(-1.));
    ui.wait(0.05);
    ui.press("down");
    assert_eq!((ui.card(), ui.glide()), (Some(card_id(2)), 0.));
    // And with less motion nothing glides.
    ui.cx.update(|cx| cx.set_reduce_motion(true));
    ui.scroll("card-image", lines(-1.));
    assert_eq!((ui.card(), ui.glide()), (Some(card_id(0)), 0.));
}

#[gpui_kit::test]
fn an_open_card_closes(cx: &mut TestAppContext) {
    let mut ui = open(cx, Setup::default());
    ui.press("secondary-2");
    let search = ui.has_focus();
    assert!(search.is_some());
    let closing: [fn(&mut Ui); 3] = [
        |ui| ui.press("escape"),
        |ui| ui.click("close-detail"),
        |ui| ui.click_beside_the_card(),
    ];
    for close in closing {
        ui.open_card(&card_id(0));
        assert_ne!(ui.has_focus(), search);
        ui.click("card-image");
        assert_eq!(ui.card(), Some(card_id(0)));
        close(&mut ui);
        assert_eq!(ui.card(), None);
        // Typing goes on where it was.
        assert_eq!(ui.has_focus(), search);
    }

    // It's the page's, so it goes with it.
    ui.open_card(&card_id(0));
    ui.press("secondary-1");
    assert_eq!((ui.tab(), ui.card()), (Tab::Home, None));

    // A dialog over it closes on its own.
    ui.open_card(&card_id(0));
    ui.click("add-to-group");
    ui.press("down");
    ui.press("enter");
    ui.press("escape");
    assert_eq!(ui.card(), Some(card_id(0)));
    ui.press("escape");
    assert_eq!(ui.card(), None);
}

#[gpui_kit::test]
fn an_open_card_works_with_the_keyboard(cx: &mut TestAppContext) {
    let mut ui = open(cx, Setup::default());
    ui.open_card(&card_id(0));
    // To find a printing, from which the arrows still go to other cards; then
    // the image's and the heading's buttons.
    ui.press("tab");
    ui.input("zzz");
    ui.sees("No printings match");
    while ui.copies() == 0 {
        ui.press("tab");
        assert_ne!(ui.card(), None, "it got to the button that closes it");
        if ui.focused("owned-add") {
            ui.press("enter");
        }
    }
    ui.press("space");
    assert_eq!(ui.copies(), 2);
    assert_eq!(ui.card(), Some(card_id(0)));
}

#[gpui_kit::test]
fn the_cards_of_a_deck_open_one_after_another(cx: &mut TestAppContext) {
    let (mut ui, _, deck) = with_deck(cx);
    mixed_deck(&mut ui, &deck);
    assert_eq!(from_top(&mut ui, "row"), [1, 2, 0, 4, 5, 3]);
    ui.click(&format!("row-main-{}", card_id(2)));
    assert_eq!(ui.steps(), [Some(true), Some(true)]);
    ui.press("down");
    assert_eq!(ui.card(), Some(card_id(0)));
    ui.sees("In Burn: 2");
    for _ in 0..3 {
        ui.press("up");
    }
    assert_eq!(ui.card(), Some(card_id(1)));
    assert_eq!(ui.steps(), [Some(false), Some(true)]);

    // One that's gone makes place for the one after it.
    ui.click("card-next");
    assert_eq!(ui.card(), Some(card_id(2)));
    ui.click("slot-remove");
    ui.sees("In Burn: 0");
    ui.press("right");
    assert_eq!(ui.card(), Some(card_id(0)));
    ui.press("left");
    assert_eq!(ui.card(), Some(card_id(1)));

    // Its foil copies are a row of their own.
    ui.click("slot-finish");
    ui.sees("Main deck · Foil");
    ui.press("down");
    assert_eq!(ui.card(), Some(card_id(0)));
    for _ in 0..5 {
        ui.press("down");
    }
    assert_eq!(ui.card(), Some(card_id(3)));
    assert_eq!(ui.steps(), [Some(true), Some(false)]);

    // From anywhere else there's nothing to go to.
    ui.press("escape");
    ui.open_card(&card_id(0));
    assert_eq!(ui.steps(), [None, None]);
    ui.press("down");
    assert_eq!(ui.card(), Some(card_id(0)));
}

#[gpui_kit::test]
fn another_printing_keeps_its_place(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            data: Some(some_cards),
            ..Setup::default()
        },
    );
    ui.collection_tab();
    assert_eq!(ui.shown().1, ["Card A", "Card B"]);
    ui.click(&format!("collection-entry-{}", ui.row(None, 0)));
    assert_eq!(ui.steps(), [Some(false), Some(true)]);
    let printing = format!("printing-{}", card_id(1));
    ui.click(&printing);
    assert_eq!(ui.card(), Some(card_id(1)));
    ui.press("down");
    assert_eq!(ui.card(), Some(card_id(2)));

    // The rules stay open from card to card, but not for one opened anew.
    ui.click("card-switch");
    ui.sees("Back to overview");
    ui.press("up");
    ui.sees("Back to overview");
    ui.press("escape");
    ui.open_card(&card_id(0));
    ui.sees_no("Back to overview");
}

/// Card A nonfoil and in foil, and Card B nonfoil.
fn foil_cards(conn: &Connection) {
    some_cards(conn);
    let foil = Slot {
        finish: Finish::Foil,
        ..Slot::new(card_id(0))
    };
    collection::add(conn, &foil, 1).unwrap();
}

/// Nothing is downloaded in tests, so there are no pictures to show it.
#[gpui_kit::test]
fn a_tile_without_a_picture_names_the_finish(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            data: Some(foil_cards),
            ..Setup::default()
        },
    );
    let deck = ui.db(|c| {
        let deck = decks::create_deck(c, "Burn", None).unwrap();
        let slot = decks::Slot::new(Board::Main, card_id(0));
        decks::add_card(c, &deck.id, &slot, 1).unwrap();
        decks::set_finish(c, &deck.id, &slot, Finish::Foil, 1).unwrap();
        deck.id
    });
    let remove = |ui: &mut Ui| {
        ui.edit(|c| {
            c.execute("DELETE FROM cards", []).unwrap();
        });
        ui.frame();
    };
    ui.collection_tab();
    ui.click_id(("collection-layout", 2usize));
    ui.sees("Foil");
    ui.open_deck(&deck);
    ui.click_id(("deck-layout", 2usize));
    ui.sees("Foil");

    // Nor is there one of a card that left the catalog.
    remove(&mut ui);
    ui.sees("Foil");
    ui.collection_tab();
    ui.sees("Foil");
}

#[gpui_kit::test]
fn a_card_of_the_collection_opens_in_its_finish(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            data: Some(foil_cards),
            ..Setup::default()
        },
    );
    let page = ui.db(|c| collection::list(c, &ListOptions::default()).unwrap());
    let rows: Vec<_> = (page.entries.iter())
        .map(|e| (format!("collection-entry-{}", e.id), e.finish))
        .collect();
    let finishes: Vec<_> = rows.iter().map(|r| r.1).collect();
    assert_eq!(finishes, [Finish::Nonfoil, Finish::Foil, Finish::Nonfoil]);
    ui.collection_tab();
    for (row, finish) in &rows {
        ui.click(row);
        assert_eq!(ui.finish(), *finish);
        ui.press("escape");
    }

    // From one to the next too, whatever was picked to look at.
    ui.click(&rows[0].0);
    ui.sees("1 of 3");
    ui.click_id(("card-finish", 1usize));
    ui.press("down");
    ui.sees("2 of 3");
    assert_eq!((ui.card(), ui.finish()), (Some(card_id(0)), Finish::Foil));
    ui.press("down");
    ui.sees("3 of 3");
    assert_eq!(
        (ui.card(), ui.finish()),
        (Some(card_id(2)), Finish::Nonfoil)
    );
    ui.press("up");
    assert_eq!((ui.card(), ui.finish()), (Some(card_id(0)), Finish::Foil));

    // Without its foil copy it goes on from the others.
    ui.click("owned-remove");
    ui.sees("1 of 2");
    assert_eq!(ui.steps(), [Some(false), Some(true)]);
}

/// Two printings of Card A, of which the second isn't made in foil.
fn one_in_foil(conn: &Connection) {
    conn.execute(
        "UPDATE cards SET oracle_id = 'same',
             finishes = iif(id = ?1, '[\"nonfoil\",\"foil\"]', '[\"nonfoil\"]')
         WHERE id IN (?1, ?2)",
        [card_id(0), card_id(1)],
    )
    .unwrap();
}

#[gpui_kit::test]
fn a_card_of_a_deck_opens_in_its_finish(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            catalog: Some(one_in_foil),
            // The user's data has a catalog of its own here.
            data: Some(|conn| {
                one_in_foil(conn);
                let deck = decks::create_deck(conn, "Burn", None).unwrap();
                let slot = decks::Slot::new(Board::Main, card_id(0));
                decks::add_card(conn, &deck.id, &slot, 2).unwrap();
                decks::set_finish(conn, &deck.id, &slot, Finish::Foil, 1).unwrap();
            }),
            ..Setup::default()
        },
    );
    let deck = ui.db(|c| decks::list_decks(c).unwrap().remove(0).deck.id);
    ui.open_deck(&deck);
    let row = format!("row-main-{}", card_id(0));
    ui.click(&row);
    assert_eq!(ui.finish(), Finish::Nonfoil);
    ui.press("escape");
    ui.click(&format!("{row}-foil"));
    assert_eq!(ui.finish(), Finish::Foil);

    ui.click(&format!("printing-{}", card_id(1)));
    assert_eq!(ui.finish(), Finish::Nonfoil, "there's no other");
    ui.click(&format!("printing-{}", card_id(0)));
    assert_eq!(ui.finish(), Finish::Foil, "it was just looked at");
    ui.click(&format!("printing-{}", card_id(1)));
    ui.click("use-printing");
    assert!(finishes_in(&ui, &deck).contains(&(1, Finish::Nonfoil, 1)));
    assert_eq!(ui.finish(), Finish::Nonfoil);
}

#[gpui_kit::test]
fn a_card_of_someones_deck_opens_in_its_finish(cx: &mut TestAppContext) {
    let mut ui = with_public_decks(cx);
    let mut card = String::new();
    ui.fake.world(|w| {
        let (deck, _) = (w.decks.iter_mut())
            .find(|(d, _)| d.deck.name == "Affinity")
            .unwrap();
        deck.cards[0].finish = "foil".into();
        card = deck.cards[0].card_id.clone();
    });
    let affinity = tile(&ui, "carol", "Affinity");
    ui.click(&affinity);
    ui.click(&format!("row-main-{card}-foil"));
    assert_eq!((ui.card(), ui.finish()), (Some(card), Finish::Foil));
}

#[gpui_kit::test]
fn a_printing_added_to_the_collection_is_listed(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            data: Some(two_cards),
            ..Setup::default()
        },
    );
    ui.collection_tab();
    ui.click(&format!("collection-entry-{}", ui.row(None, 0)));
    assert_eq!(ui.steps(), [Some(false), Some(false)]);
    ui.click(&format!("printing-{}", card_id(1)));
    assert_eq!(ui.steps(), [Some(false), Some(false)]);
    ui.click("owned-add");
    ui.sees("2 of 2");
    assert_eq!(ui.steps(), [Some(true), Some(false)]);
    ui.press("up");
    assert_eq!(ui.card(), Some(card_id(0)));
}

#[gpui_kit::test]
fn the_last_card_of_a_list_is_removed(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            data: Some(|conn| add_cards(conn, 1)),
            ..Setup::default()
        },
    );
    ui.collection_tab();
    ui.click(&format!("collection-entry-{}", ui.row(None, 0)));
    ui.sees("1 of 1");
    ui.click("owned-remove");
    assert_eq!(ui.copies(), 0);
    ui.sees_no("1 of ");
    assert_eq!(ui.steps(), [None, None]);
    // And back.
    ui.click("owned-add");
    ui.sees("1 of 1");
}

/// Card A comes in every finish. There's no price history.
fn every_finish(conn: &Connection) {
    conn.execute(
        "UPDATE cards SET finishes = ?2 WHERE id = ?1",
        [&card_id(0), r#"["nonfoil","foil","etched"]"#],
    )
    .unwrap();
}

#[gpui_kit::test]
fn etched_copies_count_without_prices(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            catalog: Some(every_finish),
            // The user's data has a catalog of its own here.
            data: Some(every_finish),
            ..Setup::default()
        },
    );
    ui.open_card(&card_id(0));
    ui.click_id(("card-finish", 2usize));
    ui.click("owned-add");
    ui.sees("This printing: 1 etched foil");
    ui.click("owned-remove");
    ui.sees("None of this printing");
}

#[gpui_kit::test]
fn only_the_finishes_of_a_card_show(cx: &mut TestAppContext) {
    fn finishes(conn: &Connection) {
        for (i, finishes) in [
            (0, r#"["foil"]"#),
            (1, r#"["nonfoil"]"#),
            (2, r#"["nonfoil","etched"]"#),
        ] {
            conn.execute(
                "UPDATE cards SET usd = 1, usd_foil = 5, finishes = ?2 WHERE id = ?1",
                [&card_id(i), finishes],
            )
            .unwrap();
        }
    }
    let mut ui = open(
        cx,
        Setup {
            catalog: Some(finishes),
            // The user's data has a catalog of its own here.
            data: Some(finishes),
            ..Setup::default()
        },
    );
    // One is all there is: its price shows, and there's nothing to pick.
    ui.open_card(&card_id(0));
    assert_eq!(ui.finish(), Finish::Foil);
    assert!(ui.has("card-only-finish") && !ui.has_id(("card-finish", 0usize)));
    ui.sees("$5.00");
    ui.sees_no("Nonfoil");
    ui.click("owned-add");
    ui.sees("This printing: 1 foil");

    // What's picked is still nonfoil.
    ui.click(&format!("printing-{}", card_id(1)));
    assert_eq!(ui.finish(), Finish::Nonfoil);
    assert!(ui.has("card-only-finish") && !ui.has_id(("card-finish", 0usize)));
    ui.sees("$1.00");
    ui.click("owned-add");
    ui.sees("This printing: 1 nonfoil");
    ui.press("escape");

    // The second of two can be etched.
    ui.open_card(&card_id(2));
    assert!(!ui.has("card-only-finish") && !ui.has_id(("card-finish", 2usize)));
    ui.click_id(("card-finish", 1usize));
    assert_eq!(ui.finish(), Finish::Etched);
    ui.click("owned-add");
    ui.sees("This printing: 1 etched foil");
}

/// Card A costs more etched, and is made of two halves.
fn etched_halves(conn: &Connection) {
    conn.execute(
        "UPDATE cards SET usd = 1, usd_foil = 1234.56, finishes = ?2 WHERE id = ?1",
        [&card_id(0), r#"["nonfoil","foil","etched"]"#],
    )
    .unwrap();
    // The same price for three days: 1.00, 2.00 and 3.00, as stored.
    for (finish, prices) in [
        ("nonfoil", vec![0xc9_u8, 1, 1]),
        ("foil", vec![0x91, 3, 1]),
        ("etched", vec![0xd9, 4, 1]),
    ] {
        conn.execute(
            "INSERT INTO price_history VALUES (?1, 'usd', ?2, 20000, ?3)",
            rusqlite::params![card_id(0), finish, prices],
        )
        .unwrap();
    }
    for (i, name, cost) in [(0, "Fire", "{1}{R}"), (1, "Ice", "{1}{U}")] {
        conn.execute(
            "INSERT INTO card_faces (card_id, face_index, name, name_folded, mana_cost)
             VALUES (?1, ?2, ?3, lower(?3), ?4)",
            rusqlite::params![card_id(0), i, name, cost],
        )
        .unwrap();
    }
}

#[gpui_kit::test]
fn etched_prices_and_the_costs_of_halves_show(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            catalog: Some(etched_halves),
            // The user's data has a catalog of its own here.
            data: Some(etched_halves),
            ..Setup::default()
        },
    );
    ui.resize(app::MIN_WINDOW_WIDTH, 747.);
    ui.open_card(&card_id(0));
    for (i, low) in ["Low $1.00", "Low $2.00", "Low $3.00"].iter().enumerate() {
        ui.click_id(("card-finish", i));
        ui.sees(low);
    }
    let etched = ElementId::from(("card-finish", 2usize));
    let etched = (ui.window)
        .update(ui.cx, |_, window, _| window.find(etched).bounds())
        .unwrap();
    assert!(etched.right() <= ui.bounds("card-panel").right() - px(18.));
    ui.click("owned-add");
    ui.sees("This printing: 1 etched foil");

    // Kept for the next card, where it's any foil.
    ui.click(&format!("printing-{}", card_id(1)));
    assert!(!ui.has_id(("card-finish", 2usize)));
    ui.click("owned-add");
    ui.sees("This printing: 1 foil");

    ui.click(&format!("printing-{}", card_id(0)));
    ui.click("card-switch");
    assert!(ui.has("face-cost-Fire") && ui.has("face-cost-Ice"));
}

/// Another 38 printings of Card A, 40 with its own two. By collector number,
/// they come after those.
fn many_printings(conn: &Connection) {
    for i in 100..138 {
        conn.execute(
            "INSERT INTO cards (id, oracle_id, name, name_folded, set_code, set_name,
                                collector_number, lang, rarity, released_at, layout, type_line,
                                cmc, colors, color_identity, finishes)
             SELECT ?1, oracle_id, name, name_folded, set_code, set_name, ?2, lang, rarity,
                    released_at, layout, type_line, cmc, colors, color_identity, finishes
             FROM cards WHERE id = ?3",
            rusqlite::params![card_id(i), i.to_string(), card_id(0)],
        )
        .unwrap();
    }
}

/// A deck with two of Card A, of which there are [`many_printings`].
fn with_printings(cx: &mut TestAppContext) -> Ui<'_> {
    let mut ui = open(
        cx,
        Setup {
            catalog: Some(many_printings),
            ..Setup::default()
        },
    );
    let deck = ui.db(|c| decks::create_deck(c, "Burn", None).unwrap().id);
    let slot = decks::Slot::new(Board::Main, card_id(0));
    ui.edit(|c| decks::add_card(c, &deck, &slot, 2).map(|_| ()).unwrap());
    ui.open_deck(&deck);
    ui
}

#[gpui_kit::test]
fn printings_are_listed(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            catalog: Some(many_printings),
            ..Setup::default()
        },
    );
    let printing = |i: usize| format!("printing-{}", card_id(i));
    ui.resize(1728., 1045.);
    ui.open_card(&card_id(0));
    let app = ui.app.clone();
    let scroll = ui.cx.update(|cx| {
        let detail = app.read(cx).detail().unwrap();
        detail.read(cx).printings_scroll().clone()
    });
    let top = || scroll.0.borrow().base_handle.offset().y;

    // One below the other, and the buttons go to the next ones.
    let tiles: Vec<_> = [0, 1, 100, 101, 102]
        .map(|i| ui.bounds(SharedString::from(printing(i))))
        .into();
    for pair in tiles.windows(2) {
        assert_eq!(
            (pair[0].left(), pair[0].size),
            (pair[1].left(), pair[1].size)
        );
        assert_eq!(pair[0].bottom(), pair[1].top());
    }
    ui.sees("1–5 of 40");
    assert_eq!(ui.enabled("printings-before"), Some(false));
    ui.click("printings-after");
    ui.sees("6–10 of 40");
    assert_eq!(ui.bounds(SharedString::from(printing(103))), tiles[0]);
    ui.click("printings-before");
    ui.sees("1–5 of 40");

    // As scrolling does, to the last one.
    assert!(!ui.has(&printing(137)));
    ui.scroll(
        "card-printings",
        ScrollDelta::Pixels(point(px(0.), px(-20_000.))),
    );
    ui.sees("36–40 of 40");
    assert_eq!(ui.enabled("printings-after"), Some(false));
    let last = ui.bounds(SharedString::from(printing(137)));
    assert_eq!(last, tiles[4]);

    // One can be looked at after the other, where they are.
    let before = top();
    for i in [136, 135] {
        ui.click(&printing(i));
        assert_eq!(ui.card(), Some(card_id(i)));
        assert_eq!(
            (top(), ui.bounds(SharedString::from(printing(137)))),
            (before, last)
        );
    }

    // One opened from elsewhere is in sight at once; another card is at the
    // start.
    ui.press("escape");
    ui.open_card(&card_id(120));
    let (list, tile) = (
        ui.bounds("card-printings"),
        ui.bounds(SharedString::from(printing(120))),
    );
    assert!(tile.top() >= list.top() && tile.bottom() <= list.bottom());
    ui.open_card(&card_id(2));
    let scroll = ui.cx.update(|cx| {
        let detail = app.read(cx).detail().unwrap();
        detail.read(cx).printings_scroll().clone()
    });
    assert_eq!(scroll.0.borrow().base_handle.offset().y, px(0.));
}

#[gpui_kit::test]
fn a_printing_is_found_by_its_number(cx: &mut TestAppContext) {
    let mut ui = with_printings(cx);
    let printing = |i: usize| format!("printing-{}", card_id(i));
    ui.click(&format!("row-main-{}", card_id(0)));
    ui.press("tab");
    ui.input("#137");
    assert!(ui.has(&printing(137)) && !ui.has(&printing(0)));
    ui.sees("1 found");
    // Enter shows the first one found; the rest stay out.
    ui.press("enter");
    assert_eq!(ui.card(), Some(card_id(137)));
    assert!(ui.has("use-printing") && !ui.has(&printing(0)));
    ui.input(" nowhere");
    ui.sees("No printings match");
    ui.press("enter");
    assert_eq!(ui.card(), Some(card_id(137)));

    // What was typed isn't for the next card.
    ui.open_card(&card_id(2));
    assert!(ui.has(&printing(2)));
    ui.sees_no("No printings match");
}

// ---------------------------------------------------------------------------
// Profile

/// Art for every card, at an address that's never asked.
fn with_art(conn: &Connection) {
    conn.execute_batch(
        "INSERT INTO card_images (card_id, art_crop) SELECT id, 'none:' FROM cards;
         UPDATE cards SET artist = 'Rebecca Guay' WHERE name = 'Card B';",
    )
    .unwrap();
}

impl Ui<'_> {
    fn open_profile(&mut self) {
        self.click("account");
        assert_eq!(self.tab(), Tab::Profile);
    }

    /// The printings whose art is the avatar and the banner, `None` if there's
    /// no page.
    fn pictures(&mut self) -> Option<[Option<String>; 2]> {
        self.frame();
        let app = self.app.clone();
        self.cx
            .update(|cx| app.read(cx).profile().read(cx).pictures())
    }
}

#[gpui_kit::test]
fn a_profile_needs_an_account(cx: &mut TestAppContext) {
    let mut ui = open(cx, Setup::default());
    ui.click("account");
    ui.sees("Email address");
    assert_eq!(ui.tab(), Tab::Decks);
    ui.press("escape");
    assert_eq!(ui.pictures(), None);
}

#[gpui_kit::test]
fn signing_out_leaves_the_profile(cx: &mut TestAppContext) {
    let mut ui = with_username(cx, |_| ());
    ui.open_profile();
    ui.sees("myname");
    // Its own button again changes nothing.
    ui.open_profile();
    ui.open_account();
    ui.click("account-sign-out");
    assert!(!ui.signed_in());
    assert_eq!(ui.tab(), Tab::Home);
    // The sign-in page took over from the settings dialog and has focus.
    assert!(ui.has("account-send-code"));
    ui.press("escape");
    ui.wait(1.);
    assert!(!ui.has("account-send-code"));
    assert!(!ui.has("profile-avatar"));
    ui.sees_no("myname");
    assert_eq!(ui.pictures(), None);
}

#[gpui_kit::test]
fn being_signed_out_leaves_the_profile(cx: &mut TestAppContext) {
    let mut ui = signed_in(cx);
    ui.open_profile();
    ui.fake.set(|s| s.refuse = Some(ErrorCode::Unauthorized));
    ui.wait(61.);
    assert!(!ui.signed_in());
    assert_eq!(ui.tab(), Tab::Home);
}

/// Those another device chose show up, without a connection too.
#[gpui_kit::test]
fn a_profile_shows_offline(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            signed_in: true,
            data: Some(with_art),
            world: Some(|fake| {
                fake.world(|w| {
                    w.profile.username = Some("myname".into());
                    w.profile.banner_card_id = Some(card_id(2));
                    // Not in this device's catalog.
                    w.profile.avatar_card_id = Some(card_id(999));
                })
            }),
            cached_friends: true,
            offline: true,
            ..Setup::default()
        },
    );
    ui.open_profile();
    ui.sees("myname");
    ui.sees("Art by Rebecca Guay");
    assert_eq!(ui.pictures(), Some([None, Some(card_id(2))]));

    // Changing one needs the server.
    ui.click("profile-banner");
    ui.click("art-remove");
    ui.wait(1.);
    assert_eq!(ui.notifications(), 1, "says that it didn't work");
    assert_eq!(ui.pictures(), Some([None, Some(card_id(2))]));
}

#[gpui_kit::test]
fn a_server_that_ignores_pictures_is_noticed(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            signed_in: true,
            data: Some(|conn| {
                with_art(conn);
                two_cards(conn);
            }),
            world: Some(|fake| fake.world(|w| w.ignores_pictures = true)),
            ..Setup::default()
        },
    );
    ui.open_profile();
    ui.click("profile-avatar");
    ui.click(&format!("art-{}", card_id(0)));
    ui.wait(1.);
    assert_eq!(ui.notifications(), 1, "says that it didn't work");
    assert_eq!(ui.pictures(), Some([None, None]));
}

#[gpui_kit::test]
fn choosing_an_avatar_and_a_banner(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            signed_in: true,
            data: Some(|conn| {
                with_art(conn);
                two_cards(conn);
            }),
            ..Setup::default()
        },
    );
    ui.open_profile();
    ui.sees("myname");
    assert_eq!(ui.pictures(), Some([None, None]));

    // From the cards they have, without searching.
    ui.click("profile-avatar");
    ui.sees("From your cards.");
    assert!(!ui.has("art-remove"), "there's nothing to remove");
    assert!(!ui.has(&format!("art-{}", card_id(2))));
    ui.click(&format!("art-{}", card_id(0)));
    ui.wait(1.);
    assert!(!ui.has("art-cancel"));
    assert_eq!(ui.pictures(), Some([Some(card_id(0)), None]));

    // From any other.
    ui.click("profile-banner");
    ui.input("card b");
    ui.wait(1.);
    assert!(!ui.has(&format!("art-{}", card_id(0))));
    ui.click(&format!("art-{}", card_id(2)));
    ui.wait(1.);
    assert_eq!(ui.pictures(), Some([Some(card_id(0)), Some(card_id(2))]));
    ui.sees("Art by Rebecca Guay");

    // Canceling keeps it, removing takes away that one only.
    ui.click("profile-avatar");
    ui.press("escape");
    ui.wait(1.);
    assert_eq!(ui.pictures(), Some([Some(card_id(0)), Some(card_id(2))]));
    ui.click("profile-avatar");
    ui.click("art-remove");
    ui.wait(1.);
    assert_eq!(ui.pictures(), Some([None, Some(card_id(2))]));

    assert_eq!(ui.notifications(), 0);
    // The account has them, not just this device.
    let kept = ui.fake.state.lock().unwrap().world.profile.clone();
    assert_eq!(kept.avatar_card_id, None);
    assert_eq!(kept.banner_card_id, Some(card_id(2)));
}

#[gpui_kit::test]
fn searching_for_art(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            signed_in: true,
            data: Some(with_art),
            ..Setup::default()
        },
    );
    ui.open_profile();
    ui.click("profile-banner");
    ui.sees("Search for a card to use its art.");
    // Enter doesn't wait, nor close the dialog.
    ui.input("card a");
    ui.press("enter");
    assert!(ui.has(&format!("art-{}", card_id(0))));
    // A query that isn't finished keeps what was found.
    ui.input(" cmc>");
    ui.wait(1.);
    ui.sees("invalid query");
    assert!(ui.has(&format!("art-{}", card_id(0))));
    ui.input("5");
    ui.wait(1.);
    ui.sees("No art matches.");
}

#[gpui_kit::test]
fn the_profile_opens_what_it_shows(cx: &mut TestAppContext) {
    let mut ui = signed_in(cx);
    ui.open_profile();
    ui.sees("No decks yet.");
    ui.sees("No cards in your collection yet.");
    // Shows up without leaving the page.
    let deck = ui.db(|c| decks::create_deck(c, "Burn", None).unwrap().id);
    ui.edit(two_cards);
    ui.sees("2 copies");
    let entry = ui.db(|c| {
        let page = collection::list(c, &ListOptions::default()).unwrap();
        page.entries[0].id.clone()
    });
    ui.click(&format!("profile-card-{entry}"));
    assert!(ui.card().is_some());
    ui.press("escape");

    ui.click(&format!("profile-deck-{deck}"));
    assert_eq!(ui.tab(), Tab::Decks);
    assert_eq!(ui.deck(), Some(("Burn".into(), 0)));
    // To the list, not the deck that was open.
    ui.open_profile();
    ui.click("profile-decks");
    assert_eq!(ui.tab(), Tab::Decks);
    assert!(!ui.has("deck-back"));
    ui.open_profile();
    ui.click("profile-collection");
    assert_eq!(ui.tab(), Tab::Collection);
}

#[gpui_kit::test]
fn the_profile_has_the_username(cx: &mut TestAppContext) {
    let mut ui = with_username(cx, |_| ());
    ui.open_profile();
    ui.sees_no("Your profile");
    let name = ui.db(|c| friends::snapshot(c).unwrap().unwrap().profile.username);
    ui.sees(&name.unwrap());
}

/// Nothing sticks out, however narrow the page.
#[gpui_kit::test]
fn the_profile_fits_the_window(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            signed_in: true,
            data: Some(|conn| {
                for i in 0..testkit::CARDS {
                    collection::add(conn, &Slot::new(card_id(i)), 1).unwrap();
                }
                for i in 0..20 {
                    decks::create_deck(conn, &format!("Deck {i}"), None).unwrap();
                }
            }),
            ..Setup::default()
        },
    );
    let (decks, cards) = ui.db(|c| {
        let page = collection::list(c, &ListOptions::default()).unwrap();
        (
            decks::list_decks(c).unwrap(),
            page.entries.into_iter().map(|e| e.id).collect::<Vec<_>>(),
        )
    });
    ui.open_profile();
    for width in [app::MIN_WINDOW_WIDTH, 1280., 2000.] {
        ui.resize(width, 900.);
        let ids = (decks.iter().map(|d| format!("profile-deck-{}", d.deck.id)))
            .chain(cards.iter().map(|id| format!("profile-card-{id}")))
            .chain(
                [
                    "profile-banner",
                    "profile-avatar",
                    "profile-account",
                    "profile-collection",
                ]
                .map(Into::into),
            );
        let mut shown = 0;
        for id in ids {
            let id = SharedString::from(id);
            let bounds = ui
                .window
                .update(ui.cx, |_, window, _| {
                    window.try_find(id.clone()).map(|e| e.bounds())
                })
                .unwrap();
            let Some(bounds) = bounds else { continue };
            shown += 1;
            assert!(
                bounds.left() >= px(0.) && bounds.right() <= px(width),
                "{id} at {width}: {bounds:?}"
            );
        }
        assert!(shown > 8, "{shown} at {width}");
    }
}

// ---------------------------------------------------------------------------
// Settings

impl Ui<'_> {
    fn preferences(&mut self) -> Preferences {
        self.cx.update(|cx| Preferences::current(cx))
    }

    fn saved(&self, name: &str) -> Option<String> {
        self.db(|c| settings::get(c, name).unwrap())
    }

    /// The theme's colors for buttons and for outlines.
    fn colors(&mut self) -> (Hsla, Hsla) {
        self.cx
            .update(|cx| (cx.theme().primary, preferences::outline(cx)))
    }
}

/// The first card costs more in euros, the second has no price in them.
fn two_currencies(conn: &Connection) {
    conn.execute(
        "UPDATE cards SET usd = 3, eur = 7, eur_foil = 20 WHERE id = ?1",
        [card_id(0)],
    )
    .unwrap();
    conn.execute("UPDATE cards SET usd = 5 WHERE id = ?1", [card_id(1)])
        .unwrap();
}

#[gpui_kit::test]
fn settings_open_with_the_gear_and_a_key(cx: &mut TestAppContext) {
    let mut ui = open(cx, Setup::default());
    ui.click("settings-button");
    assert_eq!(ui.tab(), Tab::Settings);
    for setting in ["Theme", "Accent color", "Marketplace", "Card data"] {
        ui.sees(setting);
    }
    ui.click_id(("tabs", 1usize));
    assert_eq!(ui.tab(), Tab::Search);
    ui.press("secondary-,");
    assert_eq!(ui.tab(), Tab::Settings);
    // Nothing was picked, so nothing is saved.
    assert_eq!(ui.saved("accent"), None);
}

/// Such as the price of the printing that's shown.
#[gpui_kit::test]
fn text_in_the_accent_can_be_read(cx: &mut TestAppContext) {
    let mut ui = open(cx, Setup::default());
    ui.click("settings-button");
    for appearance in [1usize, 2] {
        ui.click_id(("settings-appearance", appearance));
        for accent in Accent::ALL {
            ui.click(&format!("accent-{}", accent.key()));
            let (text, background) = ui
                .cx
                .update(|cx| (preferences::accent_text(cx), cx.theme().background));
            let contrast = preferences::contrast(text.into(), background.into());
            assert!(contrast >= 4.5, "{} {appearance}: {contrast}", accent.key());
        }
    }
}

#[gpui_kit::test]
fn an_accent_colors_the_app(cx: &mut TestAppContext) {
    let mut ui = open(cx, Setup::default());
    ui.click("settings-button");
    ui.click_id(("settings-appearance", 1usize));
    let neutral = ui.colors();
    let mut seen = vec![neutral.0];
    for accent in Accent::ALL {
        let Some(colors) = accent.colors() else {
            continue;
        };
        ui.click(&format!("accent-{}", accent.key()));
        let (primary, _) = ui.colors();
        assert_eq!(primary, Hsla::from(colors.fill));
        assert!(!seen.contains(&primary), "{accent:?}");
        seen.push(primary);
        assert_eq!(ui.saved("accent").as_deref(), Some(accent.key()));
    }

    // Still there in the dark, where its lines are different.
    let light = ui.colors();
    ui.click_id(("settings-appearance", 2usize));
    assert!(ui.cx.update(|cx| cx.theme().mode.is_dark()));
    assert_eq!(ui.colors().0, light.0);
    assert_ne!(ui.colors().1, light.1);
    assert_eq!(ui.saved("appearance").as_deref(), Some("dark"));

    ui.click_id(("settings-appearance", 1usize));
    ui.click("accent-neutral");
    assert_eq!(ui.colors(), neutral);
    assert_eq!(ui.saved("accent").as_deref(), Some("neutral"));
}

#[gpui_kit::test]
fn picked_settings_are_there_the_next_time(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            data: Some(|conn| {
                for (name, value) in [
                    ("appearance", "dark"),
                    ("accent", "green"),
                    ("motion", "reduced"),
                    ("marketplace", "cardmarket"),
                    ("start_tab", "sets"),
                    ("home_news", "off"),
                    ("card_updates", "off"),
                    ("app_updates", "off"),
                    // From another version: as if it wasn't there.
                    ("default_format", "nonsense"),
                ] {
                    settings::set(conn, name, value).unwrap();
                }
            }),
            start: true,
            ..Setup::default()
        },
    );
    assert_eq!(ui.tab(), Tab::Sets);
    let expected = Preferences {
        appearance: Appearance::Dark,
        accent: Accent::Green,
        motion: ReduceMotionPreference::Reduce,
        marketplace: Marketplace::Cardmarket,
        start: Tab::Sets,
        news: false,
        format: None,
        card_updates: false,
        app_updates: false,
    };
    assert_eq!(ui.preferences(), expected);
    assert!(ui.cx.update(|cx| cx.theme().mode.is_dark()));
    let green = Accent::Green.colors().unwrap().fill;
    assert_eq!(ui.colors().0, Hsla::from(green));
}

#[gpui_kit::test]
fn the_app_opens_on_the_picked_tab(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            start: true,
            ..Setup::default()
        },
    );
    assert_eq!(ui.tab(), Tab::Home);
    ui.click("settings-button");
    ui.pick("settings-start", 4);
    assert_eq!(ui.saved("start_tab").as_deref(), Some("collection"));
    // Only the next time.
    assert_eq!(ui.tab(), Tab::Settings);
}

#[gpui_kit::test]
fn a_marketplace_prices_everything(cx: &mut TestAppContext) {
    let mut ui = open(
        cx,
        Setup {
            data: Some(|conn| {
                two_currencies(conn);
                collection::add(conn, &Slot::new(card_id(0)), 2).unwrap();
                collection::add(conn, &Slot::new(card_id(1)), 1).unwrap();
                let deck = decks::create_deck(conn, "Burn", None).unwrap();
                let slot = decks::Slot::new(Board::Main, card_id(0));
                decks::add_card(conn, &deck.id, &slot, 3).unwrap();
            }),
            catalog: Some(two_currencies),
            ..Setup::default()
        },
    );
    let deck = ui.db(|c| decks::list_decks(c).unwrap()[0].deck.id.clone());

    ui.home_tab();
    ui.sees("$11.00");
    ui.collection_tab();
    ui.sees("$11.00");
    ui.open_deck(&deck);
    ui.sees("$9.00");
    ui.open_card(&card_id(0));
    ui.sees("$3.00");
    ui.click("card-marketplace");
    let url = ui.cx.opened_url().unwrap();
    assert!(url.starts_with("https://www.tcgplayer.com/"), "{url}");
    ui.press("escape");

    // With all of them open already.
    ui.click("settings-button");
    ui.sees("US dollars");
    ui.click_id(("settings-marketplace", 1usize));
    ui.sees("in euros");
    ui.sees_no("fresh card data");
    assert_eq!(ui.saved("marketplace").as_deref(), Some("cardmarket"));

    ui.open_card(&card_id(0));
    ui.sees("€7.00");
    ui.click("card-marketplace");
    let url = ui.cx.opened_url().unwrap();
    assert!(url.starts_with("https://www.cardmarket.com/"), "{url}");
    ui.click_id(("card-finish", 1usize));
    ui.sees("€20.00");
    ui.press("escape");
    ui.click_id(("tabs", 2usize));
    ui.sees("€21.00");
    ui.sees_no("$9.00");
    ui.collection_tab();
    ui.sees("€14.00");
    ui.sees_no("$11.00");
    ui.home_tab();
    ui.sees("€14.00");
    ui.sees_no("$11.00");
}

#[gpui_kit::test]
fn cardmarket_says_when_foil_prices_are_missing(cx: &mut TestAppContext) {
    let mut ui = open(cx, Setup::default());
    ui.click("settings-button");
    ui.sees_no("fresh card data");
    ui.click_id(("settings-marketplace", 1usize));
    ui.sees("fresh card data");
}

#[gpui_kit::test]
fn new_decks_start_with_the_picked_format(cx: &mut TestAppContext) {
    let mut ui = open(cx, Setup::default());
    ui.click("settings-button");
    // The first item is none.
    ui.pick("settings-format", 1);
    let format = ui.preferences().format;
    assert!(format.is_some());
    assert_eq!(ui.saved("default_format").as_deref(), format);

    ui.home_tab();
    ui.click("home-new-deck");
    ui.input("Burn");
    ui.press("enter");
    ui.wait(1.);
    let deck = ui.db(|c| decks::list_decks(c).unwrap().remove(0).deck);
    assert_eq!(
        (deck.name.as_str(), deck.format.as_deref()),
        ("Burn", format)
    );
}

#[gpui_kit::test]
fn no_site_is_asked_with_the_news_off(cx: &mut TestAppContext) {
    let mut ui = open(cx, Setup::default());
    ui.click("settings-button");
    ui.click("settings-news");
    assert_eq!(ui.saved("home_news").as_deref(), Some("off"));
    ui.home_tab();
    ui.leave_and_come_back();
    assert!(!ui.has("home-refresh-news"));
    ui.fake.set(|s| assert_eq!(s.news_asked, [""; 0]));

    ui.click("settings-button");
    ui.click("settings-news");
    ui.home_tab();
    assert!(ui.has("home-refresh-news"));
    ui.fake
        .set(|s| assert_eq!(s.news_asked.len(), news::SOURCES.len()));
}

/// Down to the smallest window.
#[gpui_kit::test]
fn settings_fit(cx: &mut TestAppContext) {
    let mut ui = open(cx, Setup::default());
    ui.click("settings-button");
    for width in [app::MIN_WINDOW_WIDTH, 1280., 2000.] {
        ui.resize(width, 900.);
        for id in ["accent-neutral", "accent-purple", "settings-news"] {
            let bounds = ui.bounds(SharedString::from(id));
            assert!(
                bounds.left() >= px(0.) && bounds.right() <= px(width - 20.),
                "{id} at {width}: {bounds:?}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Files, links and shopping

impl Ui<'_> {
    /// Pick a file with `text` in the open import dialog.
    fn choose_file(&mut self, name: &str, text: &str) {
        let path = self.dir.join(name);
        std::fs::write(&path, text).unwrap();
        self.click("import-file");
        (self.cx).simulate_path_prompt_response(|options| {
            assert!(options.files && !options.directories && !options.multiple);
            Some(vec![path])
        });
        self.frame();
    }

    /// Save to a file in the directory of the test, and read it.
    fn save_as(&mut self, name: &str) -> String {
        let path = self.dir.join(name);
        (self.cx).simulate_new_path_selection(|_| Some(path.clone()));
        self.frame();
        std::fs::read_to_string(path).unwrap()
    }

    fn clipboard(&self) -> Option<String> {
        self.cx.read_from_clipboard()?.text()
    }

    fn deck_sizes(&self) -> Vec<(String, Option<String>, u32)> {
        let decks = self.db(|c| decks::list_decks(c).unwrap());
        (decks.into_iter())
            .map(|d| {
                let list = self.db(|c| decks::deck(c, &d.deck.id).unwrap().unwrap());
                let copies = list.cards.iter().map(|c| c.quantity).sum();
                (d.deck.name, d.deck.format, copies)
            })
            .collect()
    }
}

#[gpui_kit::test]
fn a_collection_moves_through_csv_files(cx: &mut TestAppContext) {
    let mut ui = open(cx, Setup::default());
    ui.collection_tab();
    ui.click("collection-import");
    ui.choose_file("notes.csv", "just,some\nother,file\n");
    ui.sees("Can't read notes.csv");
    // Replacing the cards with none would lose them.
    ui.choose_file("empty.txt", "\n");
    ui.sees("Can't read empty.txt: there are no cards in it");
    ui.choose_file(
        "moxfield.csv",
        "Count,Name,Edition,Condition,Language,Foil,Collector Number\n\
         2,Card A,tst,Near Mint,English,,0\n\
         1,Card B,tst,Lightly Played,English,foil,3\n\
         1,Nothing,tst,Near Mint,English,,9\n",
    );
    ui.sees_no("Can't read");
    ui.sees("moxfield.csv");
    ui.sees("4 lines");
    // Changing one's mind.
    ui.click("import-file-remove");
    ui.sees_no("moxfield.csv");
    ui.click("import-run");
    assert_eq!(ui.copies(), 0, "nothing to import");

    let path = ui.dir.join("moxfield.csv");
    ui.click("import-file");
    ui.cx.simulate_path_prompt_response(|_| Some(vec![path]));
    ui.frame();
    ui.click("import-run");
    ui.click("import-done");
    assert_eq!(ui.copies(), 3);

    ui.pick("collection-export", 1);
    let saved = ui.save_as("mine.csv");
    assert_eq!(ui.notifications(), 1);
    assert_eq!(saved.lines().count(), 3, "{saved}");
    assert!(saved.contains(&card_id(3)), "{saved}");

    // And back, once the notification is out of the way.
    ui.wait(10.);
    ui.click("collection-import");
    ui.choose_file("mine.csv", &saved);
    ui.click("import-run");
    ui.click("import-done");
    assert_eq!(ui.copies(), 6);
    let piles = ui.db(testkit::collection_of).len();
    assert_eq!(piles, 2, "on the piles they came from");
}

#[gpui_kit::test]
fn a_deck_is_saved_as_csv(cx: &mut TestAppContext) {
    let (mut ui, _, deck) = with_deck(cx);
    ui.open_deck(&deck);
    ui.pick("deck-export", 3);
    let saved = ui.save_as("burn.csv");
    assert!(saved.lines().nth(1).unwrap().starts_with("2,Card A,"));
    assert_eq!(ui.notifications(), 1);

    // Choosing no file does nothing.
    ui.wait(10.);
    assert_eq!(ui.notifications(), 0);
    ui.pick("deck-export", 3);
    ui.cx.simulate_new_path_selection(|_| None);
    ui.frame();
    assert_eq!(ui.notifications(), 0);
}

const BURN: &str = "https://archidekt.com/decks/1/burn";

/// Opens the dialog for a new deck, with a site that has one.
fn importing_a_link(cx: &mut TestAppContext) -> Ui<'_> {
    let mut ui = open(cx, Setup::default());
    ui.cx.update(|cx| {
        cx.set_global(FetchDeck(|link| match link {
            link if Some(link) == deck_sites::find(BURN).and_then(Result::ok).as_ref() => {
                Ok(SiteDeck {
                    name: Some("Site Burn".into()),
                    format: Some("modern"),
                    text: "Deck\n4 Card A\n\nSideboard\n1 Card B\n".into(),
                    likes: 0,
                })
            }
            _ => Err(deck_sites::Error::NotFound("Archidekt")),
        }))
    });
    ui.click("import-deck");
    ui
}

#[gpui_kit::test]
fn a_deck_comes_from_its_link(cx: &mut TestAppContext) {
    let mut ui = importing_a_link(cx);
    ui.sees("Arena, MTGO and CSV lists are understood");
    ui.input(BURN);
    ui.sees("Gets the deck from Archidekt.");
    ui.click("import-run");
    ui.click("import-done");
    let modern = Some("modern".to_string());
    assert_eq!(ui.deck_sizes(), [("Site Burn".to_string(), modern, 5)]);
}

#[gpui_kit::test]
fn a_link_that_does_not_work_says_why(cx: &mut TestAppContext) {
    let mut ui = importing_a_link(cx);
    ui.input("https://archidekt.com/decks/2/gone");
    ui.click("import-run");
    ui.sees(&deck_sites::Error::NotFound("Archidekt").to_string());
    assert_eq!(ui.deck_sizes(), []);
}

#[gpui_kit::test]
fn a_closed_site_says_what_to_do(cx: &mut TestAppContext) {
    let mut ui = importing_a_link(cx);
    ui.input("https://www.moxfield.com/decks/abc");
    ui.sees("Moxfield");
    ui.sees_no("Gets the deck from");
    ui.click("import-run");
    assert_eq!(ui.deck_sizes(), []);
}

#[gpui_kit::test]
fn a_deck_is_not_replaced_with_nothing(cx: &mut TestAppContext) {
    let (mut ui, _, deck) = with_deck(cx);
    ui.open_deck(&deck);
    let before = ui.deck_sizes();
    assert!(before[0].2 > 0);
    ui.pick("deck-more", 5);
    ui.input("Name,Quantity");
    ui.click("import-run");
    ui.sees("so nothing was replaced");
    assert_eq!(ui.deck_sizes(), before);
}

/// A deck with 3 of Card A, of which one is in the collection, and 10 basic
/// lands.
fn with_missing_cards(cx: &mut TestAppContext) -> Ui<'_> {
    fn lands(conn: &Connection) {
        two_currencies(conn);
        conn.execute(
            "UPDATE cards SET type_line = 'Basic Land — Forest' WHERE id = ?1",
            [card_id(4)],
        )
        .unwrap();
    }
    let mut ui = open(
        cx,
        Setup {
            data: Some(|conn| {
                lands(conn);
                collection::add(conn, &Slot::new(card_id(1)), 1).unwrap();
                let deck = decks::create_deck(conn, "Burn", None).unwrap();
                for (card, n) in [(0, 3), (4, 10)] {
                    let slot = decks::Slot::new(Board::Main, card_id(card));
                    decks::add_card(conn, &deck.id, &slot, n).unwrap();
                }
            }),
            catalog: Some(lands),
            ..Setup::default()
        },
    );
    let deck = ui.db(|c| decks::list_decks(c).unwrap()[0].deck.id.clone());
    ui.open_deck(&deck);
    ui
}

#[gpui_kit::test]
fn missing_cards_go_to_a_store(cx: &mut TestAppContext) {
    let mut ui = with_missing_cards(cx);
    ui.click("deck-buy");
    ui.sees("you have 1 of 3");
    ui.sees("2 cards · about $6.00");
    ui.click("missing-copy");
    assert_eq!(ui.clipboard().as_deref(), Some("2 Card A\n"));
    ui.click("missing-buy");
    let url = ui.cx.opened_url().unwrap();
    assert!(url.starts_with("https://www.tcgplayer.com/massentry?"));
    assert!(url.contains("2%20Card%20A"), "{url}");
    assert!(!url.contains("Card%20C"), "{url}");

    ui.click("buy-basic-lands");
    ui.sees("12 cards");
    ui.click("missing-copy");
    let list = ui.clipboard().unwrap();
    assert_eq!(list, "2 Card A\n10 Card C\n");

    ui.click(&format!("buy-{}", card_id(0)));
    let url = ui.cx.opened_url().unwrap();
    assert!(!url.contains("massentry"), "{url}");
}

#[gpui_kit::test]
fn cardmarket_gets_a_copied_list(cx: &mut TestAppContext) {
    let mut ui = with_missing_cards(cx);
    ui.click("settings-button");
    ui.click_id(("settings-marketplace", 1usize));
    ui.click_id(("tabs", 2usize));
    ui.click("deck-buy");
    ui.sees("2 cards · about €14.00");
    ui.click("missing-buy");
    assert_eq!(ui.clipboard().as_deref(), Some("2 Card A\n"));
    let url = ui.cx.opened_url().unwrap();
    assert!(url.starts_with("https://www.cardmarket.com/"), "{url}");
}

#[gpui_kit::test]
fn a_complete_deck_has_nothing_to_buy(cx: &mut TestAppContext) {
    let (mut ui, _, deck) = with_deck(cx);
    ui.open_deck(&deck);
    assert!(ui.has("deck-buy"));
    ui.db(|c| collection::add(c, &Slot::new(card_id(0)), 2).unwrap());
    ui.cx.update(user_data::Revision::decks_changed);
    ui.frame();
    assert!(!ui.has("deck-buy"));
}

// ---------------------------------------------------------------------------
// Decks to build

/// A site with two decks, both with Card A, which leads them.
#[derive(Default)]
struct Decks(Mutex<Vec<String>>);

impl buildable::Site for Decks {
    fn popular(&self, having: &Having) -> Result<Vec<Listing>, deck_sites::Error> {
        self.0.lock().unwrap().push(format!("{having:?}"));
        let listing = |id, name: &str| Listing {
            id,
            name: name.into(),
            owner: "someone".into(),
            views: 1_200,
            comments: 0,
            size: 100,
            colors: 0,
            tags: Vec::new(),
        };
        Ok(vec![listing(1, "Far Off"), listing(2, "All There")])
    }

    fn deck(&self, id: i64) -> Result<SiteDeck, deck_sites::Error> {
        self.0.lock().unwrap().push(id.to_string());
        let cards = match id {
            1 => "1 Card B\n98 Card C",
            _ => "99 Card C",
        };
        Ok(SiteDeck {
            name: None,
            format: Some("commander"),
            text: format!("Deck\n{cards}\n\nCommander\n1 Card A\n"),
            likes: 1,
        })
    }
}

/// On the page for decks to build, with Card A, a commander, in the collection.
/// Card C is a basic land.
fn building(cx: &mut TestAppContext, site: Arc<dyn buildable::Site + Send + Sync>) -> Ui<'_> {
    let mut ui = open(
        cx,
        Setup {
            data: Some(|conn| {
                conn.execute("UPDATE cards SET legal_formats = 0xFFFF, usd = 2", [])
                    .unwrap();
                for (card, type_line) in [
                    (0, "Legendary Creature — Elf"),
                    (1, "Legendary Creature — Elf"),
                    (4, "Basic Land — Forest"),
                    (5, "Basic Land — Forest"),
                ] {
                    conn.execute(
                        "UPDATE cards SET type_line = ?2 WHERE id = ?1",
                        [&card_id(card), type_line],
                    )
                    .unwrap();
                }
                add_cards(conn, 1);
            }),
            ..Setup::default()
        },
    );
    let source = DeckSource {
        site,
        store: ui.dir.join("archidekt.sqlite"),
    };
    ui.cx.update(|cx| cx.set_global(source));
    ui.click_id(("tabs", 2usize));
    ui.click("build-deck");
    ui
}

#[gpui_kit::test]
fn decks_are_found_for_the_collection(cx: &mut TestAppContext) {
    let site = Arc::new(Decks::default());
    let mut ui = building(cx, site.clone());
    ui.sees("Which decks can you build?");
    assert!(site.0.lock().unwrap().is_empty(), "not before it's asked");

    ui.click("buildable-search");
    ui.sees("Found 2 more decks");
    assert_eq!(*site.0.lock().unwrap(), [r#"Card("Card A")"#, "1", "2"]);
    ui.sees("1,200 views · 1 like");
    ui.sees("100%");
    ui.sees("1 of 1 card · nothing to buy");
    ui.sees("50%");
    ui.sees("1 of 2 cards · 1 to buy, about $2.00");
    let text = ui.text();
    assert!(text.find("All There") < text.find("Far Off"), "{text}");

    ui.click_id(("buildable-least", 3usize));
    ui.sees("All There");
    ui.sees_no("Far Off");

    // Going by the collection as it is.
    ui.edit(|c| {
        collection::add(c, &Slot::new(card_id(2)), 1).unwrap();
    });
    ui.sees("Far Off");
    ui.edit(|c| add_cards(c, -1));
    ui.sees("No decks at 90% yet");
    ui.sees("You have 50% of the closest one, Far Off");
    assert_eq!(site.0.lock().unwrap().len(), 3, "without asking again");
}

#[gpui_kit::test]
fn found_decks_fill_the_page(cx: &mut TestAppContext) {
    let mut ui = building(cx, Arc::new(Decks::default()));
    ui.click("buildable-search");
    // Two columns, then two that are wider, neither a multiple of a tile.
    for width in [600., 807.] {
        ui.resize(width, 800.);
        let (first, second) = (ui.bounds("buildable-2"), ui.bounds("buildable-1"));
        assert_eq!(first.top(), second.top(), "at {width}");
        assert_eq!(first.left(), px(20.), "at {width}");
        assert!(
            (second.right() - px(width - 20.)).abs() < px(1.),
            "at {width}"
        );
    }
}

#[gpui_kit::test]
fn a_found_deck_can_be_kept(cx: &mut TestAppContext) {
    let mut ui = building(cx, Arc::new(Decks::default()));
    ui.click("buildable-search");
    // In the page of a deck, as if it were the user's.
    ui.click("buildable-1");
    assert_eq!(ui.deck(), Some(("Far Off".into(), 99)));
    ui.sees("You have 1 of 2 cards (50%)");
    ui.sees("By someone");
    assert!(ui.has("deck-lines"));
    assert_eq!(ui.deck_sizes(), [], "without keeping it");
    // But there's no changing it.
    for changes in ["deck-more", "deck-export", "add-results"] {
        assert!(!ui.has(changes), "{changes}");
    }
    let card_b = format!("main-{}", card_id(1));
    assert!(!ui.has(&format!("menu-{card_b}")));
    assert!(!ui.has(&format!("inc-{card_b}")));

    ui.click("deck-site");
    assert_eq!(
        ui.cx.opened_url().as_deref(),
        Some("https://archidekt.com/decks/1")
    );
    ui.click("deck-buy");
    ui.sees("1 card · about $2.00");
    ui.press("escape");
    assert_eq!(ui.deck_sizes(), []);

    ui.click("deck-save");
    assert_eq!(ui.deck(), Some(("Far Off".into(), 99)), "and its commander");
    let commander = Some("commander".to_string());
    assert_eq!(ui.deck_sizes(), [("Far Off".to_string(), commander, 100)]);
    assert_eq!(ui.copies(), 1, "the collection stays as it is");
    assert!(ui.has("deck-more"), "now it's the user's");

    // Back to where it was found, then to the decks.
    ui.in_editor(|_, _, cx| cx.emit(EditorEvent::Back));
    ui.sees("Decks you can build");
    ui.click("buildable-back");
    assert!(ui.has("build-deck"));
}

#[gpui_kit::test]
fn decks_are_built_from_a_group(cx: &mut TestAppContext) {
    let mut ui = building(cx, Arc::new(Decks::default()));
    assert!(!ui.has("buildable-from"), "there's only the collection");
    ui.edit(|c| {
        collection::add(c, &Slot::new(card_id(2)), 1).unwrap();
        let bulk = groups::create(c, "Bulk", Kind::Owned).unwrap();
        groups::add(c, &bulk.id, &Slot::new(card_id(2)), 1).unwrap();
        groups::create(c, "Wishes", Kind::Wanted).unwrap();
    });
    ui.click("buildable-search");
    ui.sees("2 of 2 cards · nothing to buy");
    ui.pick("buildable-from", 2);
    ui.sees("Which decks can you build?");
    ui.click("buildable-search");
    ui.sees("Found 2 more decks");
    ui.sees("1 of 2 cards · nothing to buy");
    ui.click("buildable-1");
    ui.sees("You have 1 of 2 cards (50%), and 1 more in your collection");
    ui.click("deck-back");

    ui.edit(|c| {
        let bulk = groups::list(c).unwrap()[0].group.id.clone();
        groups::delete(c, &bulk).unwrap();
    });
    ui.sees("2 of 2 cards · nothing to buy");
}

#[gpui_kit::test]
fn decks_can_be_of_one_commander(cx: &mut TestAppContext) {
    let site = Arc::new(Decks::default());
    let mut ui = building(cx, site.clone());
    ui.sees("Any commander");
    ui.sees_no("Card A");
    ui.click("buildable-commander");
    ui.sees("Card A");
    ui.input("nobody");
    ui.sees("No commander by that name");
    ui.press("escape");
    ui.sees("Any commander");

    ui.click("buildable-commander");
    ui.input("card a");
    ui.press("enter");
    ui.sees("No decks led by Card A yet");
    ui.click("buildable-search");
    ui.sees("Found 2 more decks");
    assert_eq!(site.0.lock().unwrap()[0], r#"Commander("Card A")"#);

    // Without the card there's no picking it, whoever leads the decks.
    ui.edit(|c| {
        collection::add(c, &Slot::new(card_id(2)), 1).unwrap();
        add_cards(c, -1);
    });
    ui.sees("Any commander");
    ui.sees("Far Off");
    ui.click("buildable-commander");
    ui.input("card a");
    ui.sees("No commander by that name");
}

#[gpui_kit::test]
fn decks_for_an_old_collection_are_not_shown(cx: &mut TestAppContext) {
    let site = Arc::new(Decks::default());
    let mut ui = building(cx, site.clone());
    ui.click("buildable-search");
    ui.sees("Far Off");
    // As many others at once as in an import.
    ui.edit(|c| {
        c.execute_batch(
            "WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 40)
             INSERT INTO collection_cards (id, card_id, oracle_id, quantity, created_at, updated_at)
             SELECT 'new ' || i, 'new ' || i, 'new ' || i, 1, 0, 0 FROM n",
        )
        .unwrap();
    });
    ui.sees("Your collection has changed a lot since the last search");
    ui.sees_no("Far Off");
    let asked = site.0.lock().unwrap().len();
    ui.click("buildable-search");
    ui.sees("Far Off");
    ui.sees_no("has changed a lot");
    let asked = site.0.lock().unwrap()[asked..].to_vec();
    assert_eq!(asked, [r#"Card("Card A")"#], "the decks were read before");
}

#[gpui_kit::test]
fn a_search_without_new_decks_is_for_the_cards_there_are(cx: &mut TestAppContext) {
    /// Has decks only the first time.
    #[derive(Default)]
    struct Once(Decks);
    impl buildable::Site for Once {
        fn popular(&self, having: &Having) -> Result<Vec<Listing>, deck_sites::Error> {
            let first = self.0.0.lock().unwrap().is_empty();
            let decks = self.0.popular(having)?;
            Ok(if first { decks } else { Vec::new() })
        }

        fn deck(&self, id: i64) -> Result<SiteDeck, deck_sites::Error> {
            self.0.deck(id)
        }
    }
    let mut ui = building(cx, Arc::new(Once::default()));
    let lead = |ui: &mut Ui| {
        ui.click("buildable-commander");
        ui.input("card a");
        ui.press("enter");
    };
    lead(&mut ui);
    ui.click("buildable-search");
    ui.sees("Far Off");
    ui.edit(|c| {
        c.execute_batch(
            "WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 40)
             INSERT INTO collection_cards (id, card_id, oracle_id, quantity, created_at, updated_at)
             SELECT 'new ' || i, 'new ' || i, 'new ' || i, 1, 0, 0 FROM n",
        )
        .unwrap();
    });
    ui.sees("has changed a lot");
    ui.click("buildable-search");
    ui.sees("No new decks this time");
    ui.sees_no("has changed a lot");
}

/// A popular deck can come before one there's more of.
#[gpui_kit::test]
fn only_decks_there_is_enough_of_are_shown(cx: &mut TestAppContext) {
    struct Popular(Decks);
    impl buildable::Site for Popular {
        fn popular(&self, having: &Having) -> Result<Vec<Listing>, deck_sites::Error> {
            self.0.popular(having)
        }

        fn deck(&self, id: i64) -> Result<SiteDeck, deck_sites::Error> {
            let mut deck = self.0.deck(id)?;
            if id == 1 {
                deck.likes = 1_000_000_000_000_000;
            }
            Ok(deck)
        }
    }
    let mut ui = building(cx, Arc::new(Popular(Decks::default())));
    ui.click("buildable-search");
    ui.sees("2 decks");
    let text = ui.text();
    assert!(text.find("Far Off") < text.find("All There"), "{text}");
    ui.click_id(("buildable-least", 3usize));
    ui.sees("1 deck,");
    ui.sees("All There");
    ui.sees_no("Far Off");
}

#[gpui_kit::test]
fn a_search_for_decks_can_fail(cx: &mut TestAppContext) {
    struct Busy;
    impl buildable::Site for Busy {
        fn popular(&self, _: &Having) -> Result<Vec<Listing>, deck_sites::Error> {
            Err(deck_sites::Error::Busy("Archidekt"))
        }

        fn deck(&self, _: i64) -> Result<SiteDeck, deck_sites::Error> {
            unreachable!()
        }
    }
    let mut ui = building(cx, Arc::new(Busy));
    ui.click("buildable-search");
    ui.sees("Archidekt is getting too many requests");
    assert!(ui.has("buildable-search"), "to try again");
}

// ---------------------------------------------------------------------------
// Public decks

/// The buttons for these parts of a deck.
const PRIMER: (&str, usize) = ("deck-pane", 2);
const COMMENTS: (&str, usize) = ("deck-pane", 3);

fn stats(views: u64, likes: u64, comments: u64) -> DeckStats {
    DeckStats {
        views,
        likes,
        comments,
    }
}

/// Signed in as "myname", with the empty deck Burn open.
fn with_named_deck(cx: &mut TestAppContext) -> (Ui<'_>, String) {
    let (mut ui, _, deck) = with_deck(cx);
    ui.fake
        .world(|w| w.profile.username = Some("myname".into()));
    // What a sync brings along.
    ui.wait(60.);
    ui.fake.take();
    ui.fake.take_social();
    (ui, deck)
}

fn is_public(ui: &Ui, deck: &str) -> bool {
    ui.db(|c| decks::deck(c, deck).unwrap().unwrap().deck.public)
}

#[gpui_kit::test]
fn signed_out_there_is_nothing_about_public_decks(cx: &mut TestAppContext) {
    let mut ui = open(cx, Setup::default());
    let deck = ui.db(|c| decks::create_deck(c, "Burn", None).unwrap().id);
    // Left over from when there was an account.
    ui.db(|c| {
        let update = DeckUpdate {
            public: Some(true),
            ..DeckUpdate::default()
        };
        decks::update_deck(c, &deck, &update).unwrap();
    });
    ui.edit(|_| {});
    assert_eq!(ui.decks(), ["Burn"]);
    assert!(!ui.has("public-decks"));
    assert!(!ui.has(&format!("deck-public-{deck}")));
    ui.open_deck(&deck);
    assert!(!ui.has("deck-visibility"));
    assert!(ui.has_id(PRIMER) && !ui.has_id(COMMENTS));
}

#[gpui_kit::test]
fn a_deck_is_made_public_and_private_again(cx: &mut TestAppContext) {
    let (mut ui, deck) = with_named_deck(cx);
    ui.sees("Private");
    assert!(!ui.has_id(COMMENTS));
    // It says what that means first, and can be left at that.
    ui.pick("deck-visibility", 2);
    ui.click("cancel");
    assert!(!is_public(&ui, &deck));

    ui.pick("deck-visibility", 2);
    ui.click("ok");
    assert!(is_public(&ui, &deck));
    ui.sees("Public");
    assert!(ui.has_id(COMMENTS));
    ui.fake.publishes("myname", &deck, &[], stats(12, 3, 0));
    ui.wait(5.);
    assert_eq!(ui.fake.take(), ["sync"]);
    let other = Other::new(&ui.fake);
    let there = |c: &Connection| decks::deck(c, &deck).unwrap().unwrap().deck.public;
    assert!(there(&other.conn), "the server knows");
    // Its numbers come with the friends.
    ui.sees("12 views · 3 likes");

    // Private needs no thinking over. The comments go with it.
    ui.click_id(COMMENTS);
    ui.sees("No comments yet.");
    ui.pick("deck-visibility", 1);
    assert!(!is_public(&ui, &deck));
    assert!(!ui.has_id(COMMENTS));
    ui.sees_no("No comments yet.");
    ui.sees_no("12 views");
    ui.wait(5.);
    other.sync();
    assert!(!there(&other.conn));
}

#[gpui_kit::test]
fn a_public_deck_needs_a_username(cx: &mut TestAppContext) {
    let mut ui = unconfirmed(
        cx,
        Some(|c| {
            decks::create_deck(c, "Burn", None).unwrap();
        }),
    );
    let deck: String = ui.db(|c| {
        c.query_row("SELECT id FROM decks", [], |r| r.get(0))
            .unwrap()
    });
    ui.open_deck(&deck);
    ui.fake.person("bob");
    ui.pick("deck-visibility", 2);
    assert!(!ui.has("ok"));
    ui.input("bob");
    ui.press("enter");
    // Taken: asked again, with what was typed.
    assert_eq!(ui.notifications(), 1);
    assert!(ui.has("name-form-ok") && !ui.has("ok"));
    ui.input("by");
    ui.press("enter");
    let mut name = None;
    ui.fake.world(|w| name = w.profile.username.clone());
    assert_eq!(name.as_deref(), Some("bobby"));
    assert!(!is_public(&ui, &deck));
    ui.click("ok");
    assert!(is_public(&ui, &deck));
}

#[gpui_kit::test]
fn whether_a_deck_is_public_comes_from_other_devices(cx: &mut TestAppContext) {
    let (mut ui, other, deck) = with_deck(cx);
    ui.sees("Private");
    other.edit(|c| {
        let update = DeckUpdate {
            public: Some(true),
            ..DeckUpdate::default()
        };
        decks::update_deck(c, &deck, &update).unwrap();
    });
    ui.fake.publishes("myname", &deck, &[], stats(1, 0, 0));
    ui.wait(60.);
    ui.sees("Public");
    ui.sees("1 view");
    // On its tile too.
    ui.click("deck-back");
    assert!(ui.has(&format!("deck-public-{deck}")));
}

/// The public decks of three people, on the page that lists them. Bob is a
/// friend.
fn with_public_decks(cx: &mut TestAppContext) -> Ui<'_> {
    let mut ui = with_username(cx, |fake| {
        fake.befriend("bob");
        fake.person("carol");
        fake.publishes("bob", "Elves", &[(0, 4), (2, 1)], stats(5, 1, 0));
        fake.publishes("carol", "Dredge", &[(4, 4)], stats(9, 0, 0));
        fake.publishes("carol", "Affinity", &[(4, 2)], stats(1, 7, 0));
        fake.publishes("myname", "Mine", &[], stats(0, 0, 0));
    });
    ui.click_id(("tabs", 2usize));
    ui.click("public-decks");
    ui
}

fn listed(ui: &mut Ui) -> Vec<String> {
    ui.frame();
    let app = ui.app.clone();
    (ui.cx).update(|cx| app.read(cx).public_decks().read(cx).names())
}

fn tile(ui: &Ui, username: &str, deck: &str) -> String {
    let mut owner = the_account().id;
    ui.fake.world(|w| {
        if let Some(person) = w.people.iter().find(|p| p.username == username) {
            owner = person.id.clone();
        }
    });
    format!("public-{owner}-{deck}")
}

#[gpui_kit::test]
fn public_decks_are_listed(cx: &mut TestAppContext) {
    let mut ui = with_public_decks(cx);
    assert_eq!(ui.fake.take_social(), ["decks 0"]);
    assert_eq!(listed(&mut ui), ["Mine", "Affinity", "Dredge"]);
    ui.sees("By you");
    ui.sees("By carol");
    ui.sees("Modern · 4 cards");
    ui.click("public-more");
    assert_eq!(listed(&mut ui), ["Mine", "Affinity", "Dredge", "Elves"]);
    assert_eq!(ui.fake.take_social(), ["decks 3"]);
    assert!(!ui.has("public-more"));

    ui.click_id(("public-sort", 1usize));
    assert_eq!(listed(&mut ui), ["Affinity", "Elves", "Dredge"]);
    ui.click_id(("public-sort", 2usize));
    assert_eq!(listed(&mut ui), ["Dredge", "Elves", "Affinity"]);
    ui.click_id(("public-whose", 1usize));
    assert_eq!(listed(&mut ui), ["Elves"]);
    ui.click_id(("public-whose", 0usize));

    // Typing doesn't ask for every letter.
    ui.fake.take_social();
    let app = ui.app.clone();
    ui.window
        .update(ui.cx, |_, window, cx| {
            let search = app.read(cx).public_decks().read(cx).search_box();
            search.update(cx, |i, cx| i.focus(window, cx));
        })
        .unwrap();
    ui.input("ca");
    ui.input("rol");
    ui.wait(1.);
    assert_eq!(ui.fake.take_social(), ["decks 0 like carol"]);
    assert_eq!(listed(&mut ui), ["Dredge", "Affinity"]);
    ui.input("ine");
    ui.wait(1.);
    ui.sees("No public decks for “caroline”");
}

#[gpui_kit::test]
fn a_public_deck_is_looked_at_liked_and_copied(cx: &mut TestAppContext) {
    let mut ui = with_public_decks(cx);
    let affinity = tile(&ui, "carol", "Affinity");
    ui.click(&affinity);
    assert_eq!(ui.deck(), Some(("Affinity".into(), 2)));
    ui.sees("By carol · Modern · 2 cards");
    // This look is one of them.
    ui.sees("2 views · 7 likes");
    // It isn't the user's.
    assert!(!ui.has("deck-visibility"));
    assert!(!ui.has("deck-more"));
    assert_eq!(ui.decks(), [""; 0]);

    ui.fake.take_social();
    ui.click("deck-like");
    ui.sees("2 views · 8 likes");
    ui.click("deck-like");
    ui.sees("2 views · 7 likes");
    ui.click("deck-like");
    assert_eq!(
        ui.fake.take_social(),
        ["like Affinity", "unlike Affinity", "like Affinity"]
    );
    // The list knows what was seen here, without asking again.
    ui.click("deck-back");
    let stats = format!("{affinity}-stats");
    assert!(ui.has(&stats));
    let numbers = ui.text();
    assert!(numbers.lines().any(|l| l == "8"), "{numbers}");

    ui.click(&affinity);
    ui.click("deck-save");
    assert_eq!(ui.deck(), Some(("Affinity".into(), 2)));
    ui.sees("Private");
    assert_eq!(ui.decks(), ["Affinity"]);
}

#[gpui_kit::test]
fn someones_categories_are_shown_and_copied(cx: &mut TestAppContext) {
    let mut ui = with_public_decks(cx);
    ui.fake.world(|w| {
        let (elves, _) = (w.decks.iter_mut())
            .find(|(d, _)| d.deck.name == "Elves")
            .unwrap();
        elves.categories = vec![DeckCategoriesRow {
            deck_id: "Elves".into(),
            oracle_id: oracle_of(2),
            categories: vec!["Ramp".into()],
            updated_at: 0,
        }];
    });
    ui.db(|c| settings::set(c, "deck_group", "category").unwrap());

    // Someone's deck without any goes by type instead.
    let affinity = tile(&ui, "carol", "Affinity");
    ui.click(&affinity);
    ui.sees("Instants (2)");
    ui.sees_no("Uncategorized");
    // Nor is it on the menu.
    ui.pick("deck-group", 2);
    ui.sees("Mana value");
    ui.click("deck-back");

    ui.click("public-more");
    ui.db(|c| settings::set(c, "deck_group", "category").unwrap());
    let elves = tile(&ui, "bob", "Elves");
    ui.click(&elves);
    ui.sees("Ramp (1)");
    ui.sees("Uncategorized (4)");
    assert!(!ui.has("category-Ramp"), "they aren't the user's to change");
    ui.click("deck-save");
    ui.sees("Ramp (1)");
    assert!(ui.has("category-Ramp"));
}

#[gpui_kit::test]
fn a_like_the_server_doesnt_hear_of_is_taken_back(cx: &mut TestAppContext) {
    let mut ui = with_public_decks(cx);
    let affinity = tile(&ui, "carol", "Affinity");
    ui.click(&affinity);
    ui.fake.set(|s| s.offline = true);
    ui.click("deck-like");
    ui.sees("2 views · 7 likes");
    assert_eq!(ui.notifications(), 1);
}

#[gpui_kit::test]
fn the_users_own_public_deck_opens_as_theirs(cx: &mut TestAppContext) {
    let (mut ui, deck) = with_named_deck(cx);
    ui.fake.publishes("myname", &deck, &[], stats(0, 0, 0));
    ui.click("deck-back");
    ui.click("public-decks");
    ui.fake.take_social();
    let tile = tile(&ui, "myname", &deck);
    ui.click(&tile);
    assert_eq!(ui.fake.take_social(), [""; 0], "not a view");
    assert!(ui.has("deck-more"));
}

#[gpui_kit::test]
fn a_deck_made_private_meanwhile_is_gone(cx: &mut TestAppContext) {
    let mut ui = with_public_decks(cx);
    let dredge = tile(&ui, "carol", "Dredge");
    ui.fake
        .world(|w| w.decks.retain(|(d, _)| d.deck.name != "Dredge"));
    ui.click(&dredge);
    assert_eq!(ui.notifications(), 1);
    assert_eq!(listed(&mut ui), ["Mine", "Affinity", "Elves"]);
}

#[gpui_kit::test]
fn comments_are_read_written_and_deleted(cx: &mut TestAppContext) {
    let mut ui = with_public_decks(cx);
    for text in ["first", "second", "third"] {
        ui.fake.comments("bob", "Affinity", text);
    }
    let affinity = tile(&ui, "carol", "Affinity");
    ui.click(&affinity);
    ui.click_id(COMMENTS);
    ui.sees("third");
    ui.sees("second");
    ui.sees_no("first");
    ui.click("comments-older");
    ui.sees("first");
    assert!(!ui.has("comments-older"));

    let write = |ui: &mut Ui, text: &str| {
        let app = ui.app.clone();
        ui.window
            .update(ui.cx, |_, window, cx| {
                let editor = app.read(cx).editor().unwrap();
                let text_box = editor.read(cx).comments().read(cx).text_box();
                text_box.update(cx, |t, cx| t.focus(window, cx));
            })
            .unwrap();
        ui.input(text);
    };
    ui.fake.take_social();
    ui.click("comment-post");
    assert_eq!(ui.fake.take_social(), [""; 0], "nothing to say");
    // What's written stays until it has arrived.
    write(&mut ui, "Nice deck");
    ui.fake.set(|s| s.offline = true);
    ui.click("comment-post");
    ui.sees("Can't reach the server");
    ui.fake.set(|s| s.offline = false);
    ui.click("comment-post");
    ui.sees_no("Can't reach the server");
    ui.sees("Nice deck");
    ui.sees("myname");
    ui.sees("4 comments");

    // Deleting asks first. Other people's can't be, on their deck.
    let mut mine = String::new();
    ui.fake.world(|w| mine = w.decks[2].1[0].id.clone());
    ui.pick(&format!("comment-menu-{mine}"), 1);
    ui.click("ok");
    ui.sees_no("Nice deck");
    ui.sees("3 comments");

    // Bob's go when he's blocked, and he with his decks.
    ui.pick("comment-menu-c-third", 1);
    ui.click("ok");
    ui.sees_no("third");
    ui.click("deck-back");
    assert_eq!(listed(&mut ui), ["Mine", "Affinity", "Dredge"]);
    assert!(!ui.has("public-more"));
}

#[gpui_kit::test]
fn the_owner_can_delete_any_comment(cx: &mut TestAppContext) {
    let (mut ui, deck) = with_named_deck(cx);
    ui.edit(|c| {
        let update = DeckUpdate {
            public: Some(true),
            ..DeckUpdate::default()
        };
        decks::update_deck(c, &deck, &update).unwrap();
    });
    ui.frame();
    // The server hasn't heard of it.
    ui.click_id(COMMENTS);
    ui.sees("it goes public with the next sync");
    ui.fake.person("bob");
    ui.fake.publishes("myname", &deck, &[], stats(4, 0, 0));
    ui.wait(5.);
    ui.sees("No comments yet.");
    // Someone writes: it's there after a sync.
    ui.fake.comments("bob", &deck, "Boo");
    ui.wait(60.);
    ui.sees("Boo");
    ui.sees("4 views · 1 comment");
    ui.pick("comment-menu-c-Boo", 1);
    ui.click("ok");
    ui.sees_no("Boo");
    ui.sees_no("1 comment");
}

#[gpui_kit::test]
fn commenting_needs_a_username(cx: &mut TestAppContext) {
    let mut ui = unconfirmed(cx, None);
    ui.fake.person("bob");
    ui.fake.publishes("bob", "Elves", &[], stats(0, 0, 0));
    ui.click("public-decks");
    let elves = tile(&ui, "bob", "Elves");
    ui.click(&elves);
    ui.click_id(COMMENTS);
    assert!(!ui.has("comment-post"));
    ui.click("comment-username");
    ui.input("alice");
    ui.press("enter");
    assert!(ui.has("comment-post"));
}

#[gpui_kit::test]
fn other_peoples_decks_go_with_the_account(cx: &mut TestAppContext) {
    let mut ui = with_public_decks(cx);
    let affinity = tile(&ui, "carol", "Affinity");
    ui.click(&affinity);
    ui.sees("By carol");
    ui.fake.world(|w| w.refuse = Some(ErrorCode::Unauthorized));
    ui.click("deck-like");
    ui.wait(1.);
    assert!(!ui.signed_in());
    ui.sees_no("By carol");
    assert_eq!(ui.decks(), [""; 0]);
    assert!(ui.has("new-deck") && !ui.has("public-decks"));
}

// ---------------------------------------------------------------------------
// Combos

/// Commander Spellbook with a combo of Card A, and one of it and Card B. The
/// first time it's asked, it can't be reached.
#[derive(Default)]
struct Spellbook(AtomicU32);

impl combos::Source for Spellbook {
    fn get(&self, _: Option<&str>) -> Result<Option<combos::Download>, combos::Error> {
        if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
            return Err(combos::Error::Busy);
        }
        let combo = |id: &str, cards: &[usize]| {
            let uses: Vec<_> = (cards.iter())
                .map(|card| serde_json::json!({"card": {"oracleId": oracle_of(*card)}}))
                .collect();
            serde_json::json!({
                "id": id, "uses": uses, "identity": "C", "popularity": 1,
                "description": format!("Step of {id}."),
                "produces": [{"feature": {"name": format!("Infinite {id}"), "status": "S"}}],
            })
        };
        let file = serde_json::json!({
            "timestamp": "2026-12-26T00:00:00",
            "variants": [combo("one", &[0]), combo("two", &[0, 2])],
        });
        Ok(Some(combos::Download {
            etag: None,
            body: Box::new(std::io::Cursor::new(file.to_string().into_bytes())),
        }))
    }
}

#[gpui_kit::test]
fn a_deck_lists_its_combos(cx: &mut TestAppContext) {
    let (mut ui, _, deck) = with_deck(cx);
    let site = Arc::new(Spellbook::default());
    let store = ui.dir.join("spellbook.sqlite");
    ui.cx
        .update(|cx| crate::combos::init(site.clone(), store, cx));
    ui.open_deck(&deck);
    ui.click_id(("deck-pane", 2usize));
    ui.sees("Which combos are in this deck?");
    assert_eq!(site.0.load(Ordering::SeqCst), 0, "not before it's asked");

    ui.click("combos-update");
    ui.sees("getting too many requests");
    ui.click("combos-update");
    ui.sees("In this deck · 1");
    ui.sees("Infinite one");
    ui.sees("2 known combos as of Dec 26, 2026");
    assert!(!ui.has("combo-text-one"));
    ui.click("combo-steps-one");
    assert!(ui.has("combo-text-one"));
    ui.click("combo-page-one");
    assert_eq!(
        ui.cx.opened_url().as_deref(),
        Some("https://commanderspellbook.com/combo/one/")
    );

    // Adding the card that's missing.
    ui.sees("One card away");
    ui.sees("With Card A");
    ui.sees("Not in your collection");
    let missing = [2, 3].map(|i| format!("combo-add-{}", card_id(i)));
    let add = missing.iter().find(|id| ui.has(id)).unwrap().clone();
    ui.click(&add);
    ui.sees("In this deck · 2");
    ui.sees_no("One card away");
    assert_eq!(site.0.load(Ordering::SeqCst), 2, "without asking again");
}

/// The deck's printing left the catalog, so its combos show another.
#[gpui_kit::test]
fn a_combo_has_the_finish_of_the_deck(cx: &mut TestAppContext) {
    let (mut ui, _, deck) = with_deck(cx);
    let store = ui.dir.join("spellbook.sqlite");
    let site = Arc::new(Spellbook(AtomicU32::new(1)));
    ui.cx.update(|cx| crate::combos::init(site, store, cx));
    ui.edit(|c| {
        let slot = decks::Slot::new(Board::Main, card_id(0));
        decks::set_finish(c, &deck, &slot, Finish::Foil, 2).unwrap();
        let gone = "DELETE FROM cards WHERE id = ?1";
        assert_eq!(c.execute(gone, [card_id(0)]).unwrap(), 1);
    });
    ui.open_deck(&deck);
    ui.click_id(("deck-pane", 2usize));
    ui.click("combos-update");
    ui.sees("In this deck · 1");
    ui.click(&format!("piece-one-{}", card_id(1)));
    assert_eq!((ui.card(), ui.finish()), (Some(card_id(1)), Finish::Foil));
}

/// Card B is one.
fn a_game_changer(conn: &Connection) {
    let sql = "UPDATE cards SET game_changer = 1 WHERE id = ?1";
    assert_eq!(conn.execute(sql, [card_id(2)]).unwrap(), 1);
}

#[gpui_kit::test]
fn a_bracket_can_be_picked(cx: &mut TestAppContext) {
    let setup = Setup {
        data: Some(a_game_changer),
        ..Setup::default()
    };
    let mut ui = open(cx, setup);
    let deck = ui.db(|c| {
        decks::create_deck(c, "Chairs", Some("commander"))
            .unwrap()
            .id
    });
    let add = |ui: &mut Ui, card, copies| {
        let slot = decks::Slot::new(Board::Main, card_id(card));
        ui.edit(|c| {
            decks::add_card(c, &deck, &slot, copies)
                .map(|_| ())
                .unwrap()
        });
        ui.frame();
    };
    let saved = |ui: &Ui| ui.db(|c| decks::deck(c, &deck).unwrap().unwrap().deck.bracket);
    add(&mut ui, 0, 1);
    ui.open_deck(&deck);
    ui.sees("Battlecruiser");

    // The same limits as the estimate's: nothing to warn about.
    ui.pick("bracket-menu", 1);
    assert!(!ui.has("ok"), "no dialog");
    assert_eq!(saved(&ui), Some(Bracket::Exhibition));
    ui.sees("Exhibition");
    ui.sees("Around 9 turns of setup before losing");
    assert!(!ui.has("bracket-mismatch"));
    ui.hover("bracket-estimate");
    ui.wait(1.);
    ui.sees("The lowest bracket that allows its cards is 2, Battlecruiser.");
    ui.hover("deck-back");
    ui.wait(1.);

    // The cards change after it was picked.
    add(&mut ui, 2, 4);
    ui.sees("Exhibition");
    ui.sees_no("none allowed");
    ui.hover("bracket-mismatch");
    ui.wait(1.);
    ui.sees("This deck has too much for bracket 1, Exhibition:");
    ui.sees("4 game changers (none allowed)");
    ui.sees("Its cards make it at least bracket 4, High-Power.");
    ui.sees_no("Picked for this deck");
    ui.hover("deck-back");
    ui.wait(1.);

    // Another that doesn't match, first not and then all the same.
    ui.pick("bracket-menu", 3);
    assert!(ui.has("ok"), "it asks first");
    ui.press("escape");
    assert!(!ui.has("ok"));
    assert_eq!(saved(&ui), Some(Bracket::Exhibition));
    ui.pick("bracket-menu", 3);
    ui.click("ok");
    assert_eq!(saved(&ui), Some(Bracket::Clash));
    ui.sees("Around 7 turns of setup before losing");
    assert!(ui.has("bracket-mismatch"));

    // More than the cards ask for is how it's meant to play.
    ui.pick("bracket-menu", 5);
    assert!(!ui.has("ok"), "no dialog");
    assert_eq!(saved(&ui), Some(Bracket::Unlimited));
    assert!(!ui.has("bracket-mismatch"));

    ui.pick("bracket-menu", 6);
    assert_eq!(saved(&ui), None);
    ui.sees("High-Power");
}

/// It's the owner's to see and to take back, whatever is known of the cards.
#[gpui_kit::test]
fn a_picked_bracket_shows_without_an_estimate(cx: &mut TestAppContext) {
    let mut ui = open(cx, Setup::default());
    let deck = ui.db(|c| {
        let deck = decks::create_deck(c, "Chairs", Some("commander")).unwrap();
        deck.id
    });
    let update = |ui: &mut Ui, update: DeckUpdate| {
        ui.edit(|c| decks::update_deck(c, &deck, &update).map(|_| ()).unwrap());
        ui.frame();
    };
    let pick = || DeckUpdate {
        bracket: Some(Some(Bracket::Clash)),
        ..DeckUpdate::default()
    };
    let format = |format: &str| DeckUpdate {
        format: Some(Some(format.into())),
        ..DeckUpdate::default()
    };
    let saved = |ui: &Ui| ui.db(|c| decks::deck(c, &deck).unwrap().unwrap().deck.bracket);

    // No cards.
    update(&mut ui, pick());
    ui.open_deck(&deck);
    ui.sees("Clash");
    update(&mut ui, format("modern"));
    assert!(!ui.has("deck-bracket"), "not for that format");
    update(&mut ui, format("commander"));
    ui.pick("bracket-menu", 6);
    assert_eq!(saved(&ui), None);
    assert!(!ui.has("deck-bracket"));

    // No reading the combos.
    let store = ui.dir.join("spellbook.sqlite");
    std::fs::write(
        &store,
        "not a database, but long enough to be told from one".repeat(99),
    )
    .unwrap();
    let site = Arc::new(Spellbook::default());
    ui.cx.update(|cx| crate::combos::init(site, store, cx));
    update(&mut ui, pick());
    ui.sees("Couldn't estimate it");
    ui.sees("Clash");
    ui.hover("bracket-estimate");
    ui.wait(1.);
    ui.sees("Picked for this deck, by how it's meant to play.");
    ui.hover("deck-back");
    ui.wait(1.);
    ui.pick("bracket-menu", 6);
    assert_eq!(saved(&ui), None);
    ui.sees("Couldn't estimate it");
    ui.sees_no("Clash");
}

#[gpui_kit::test]
fn cards_can_be_added_in_short_windows(cx: &mut TestAppContext) {
    let mut ui = open(cx, Setup::default());
    let deck = ui.db(|c| {
        let deck = decks::create_deck(c, "Chairs", Some("commander")).unwrap();
        // None of it is allowed.
        for board in [Board::Commander, Board::Main] {
            for card in 0..3 {
                let slot = decks::Slot::new(board, card_id(card));
                decks::add_card(c, &deck.id, &slot, 5).unwrap();
            }
        }
        deck.id
    });
    ui.open_deck(&deck);
    ui.in_editor(|e, window, cx| e.search_box().update(cx, |i, cx| i.focus(window, cx)));
    ui.input("Card");
    ui.wait(1.);
    for height in [480., 599., 600., 719., 720., 1000.] {
        ui.resize(app::MIN_WINDOW_WIDTH, height);
        let results = ui.bounds("add-results");
        let issues = ui.bounds("legality-issues");
        assert!(issues.size.height >= px(30.), "{height}: {issues:?}");
        assert!(results.size.height >= px(60.), "{height}: {results:?}");
        assert!(results.bottom() <= px(height), "{height}: {results:?}");
        let add = ui.bounds(SharedString::from(format!("add-{}", card_id(0))));
        assert!(add.bottom() <= results.bottom(), "{height}: {add:?}");
    }
    ui.resize(app::MIN_WINDOW_WIDTH, 480.);
    ui.click(&format!("add-{}", card_id(0)));
    assert_eq!(ui.deck(), Some(("Chairs".into(), 16)));
}

#[gpui_kit::test]
fn someones_deck_shows_the_bracket_they_picked(cx: &mut TestAppContext) {
    let mut ui = with_public_decks(cx);
    ui.edit(a_game_changer);
    ui.fake.world(|w| {
        for (deck, _) in &mut w.decks {
            deck.deck.format = Some("commander".into());
            deck.deck.bracket = Some(1);
        }
    });
    ui.click("public-more");
    let elves = tile(&ui, "bob", "Elves");
    ui.click(&elves);
    ui.sees("Exhibition");
    assert!(!ui.has("bracket-menu"), "theirs to change");
    ui.hover("bracket-mismatch");
    ui.wait(1.);
    ui.sees("1 game changer (none allowed)");
    ui.click("deck-back");

    let dredge = tile(&ui, "carol", "Dredge");
    ui.click(&dredge);
    ui.sees("Exhibition");
    assert!(!ui.has("bracket-mismatch"));
}

#[gpui_kit::test]
fn two_card_combos_count_for_the_bracket(cx: &mut TestAppContext) {
    let (mut ui, _, _) = with_deck(cx);
    let deck = ui.db(|c| decks::create_deck(c, "Two", Some("commander")).unwrap().id);
    ui.edit(|c| {
        for card in [0, 2] {
            let slot = decks::Slot::new(Board::Main, card_id(card));
            decks::add_card(c, &deck, &slot, 1).unwrap();
        }
    });
    let store = ui.dir.join("spellbook.sqlite");
    let site = Arc::new(Spellbook::default());
    ui.cx.update({
        let store = store.clone();
        |cx| crate::combos::init(site, store, cx)
    });
    ui.open_deck(&deck);
    ui.sees("Battlecruiser");
    assert!(!store.exists(), "not made for that");

    // The way to get them.
    ui.click("bracket-no-combos");
    ui.sees("Which combos are in this deck?");
    ui.click("combos-update");
    ui.click("combos-update");
    ui.sees("High-Power");
    ui.sees("1 two-card combo");
    ui.sees("In this deck · 2");
    assert!(!ui.has("bracket-no-combos"));
    // And to those there are.
    ui.click_id(("deck-pane", 0usize));
    ui.sees_no("In this deck · 2");
    ui.click("bracket-combos");
    ui.sees("In this deck · 2");
}

// ---------------------------------------------------------------------------
// Card data

/// Scryfall and MTGJSON: the test cards, all for $9, and a new one.
#[derive(Default)]
struct NewCards {
    offline: AtomicBool,
    /// What was asked for, in order.
    asked: Mutex<Vec<&'static str>>,
}

impl NewCards {
    fn request(&self, what: &'static str) -> Result<(), catalog::Error> {
        self.asked.lock().unwrap().push(what);
        match self.offline.load(Ordering::SeqCst) {
            true => Err(std::io::Error::other("no network").into()),
            false => Ok(()),
        }
    }

    /// What was asked for since the last call.
    fn take(&self) -> Vec<&'static str> {
        std::mem::take(&mut self.asked.lock().unwrap())
    }
}

impl refresh::Source for NewCards {
    fn cards(
        &self,
        _: catalog::BulkKind,
        have: Option<&str>,
        dir: &Path,
        _: &mut dyn FnMut(catalog::Bytes),
    ) -> Result<Option<PathBuf>, catalog::Error> {
        self.request("cards")?;
        let name = "default_cards-1.jsonl.gz";
        if have == Some(name) {
            return Ok(None);
        }
        let card = |id: String, oracle_id: String, name: &str, number: usize| {
            let card = serde_json::json!({
                "id": id, "oracle_id": oracle_id, "name": name, "lang": "en",
                "layout": "normal", "set": "tst", "set_name": "Test", "rarity": "common",
                "collector_number": number.to_string(), "released_at": "2020-01-01",
                "type_line": "Instant", "finishes": ["nonfoil"], "games": ["paper"],
                "prices": {"usd": "9.00"},
            });
            format!("{card}\n")
        };
        let mut lines: String = (0..4)
            .map(|i| {
                let name = ["Card A", "Card B"][i / 2];
                card(card_id(i), oracle_of(i), name, i)
            })
            .collect();
        lines += &card("new".into(), "new".into(), "Card New", 99);
        std::fs::write(dir.join(name), lines)?;
        Ok(Some(dir.join(name)))
    }

    fn sets(&self, dir: &Path) -> Result<PathBuf, catalog::Error> {
        let set = serde_json::json!({
            "code": "tst", "name": "Brand New Set", "set_type": "expansion",
            "released_at": "2020-01-01", "card_count": 5,
        });
        let path = dir.join("sets-1.json");
        std::fs::write(&path, serde_json::json!({"data": [set]}).to_string())?;
        Ok(path)
    }

    fn drops(&self, _: &Path) -> Result<PathBuf, catalog::Error> {
        Err(std::io::Error::other("none").into())
    }

    fn prices(&self, dir: &Path) -> Result<Files, catalog::Error> {
        self.request("prices")?;
        let files = Files {
            prices: dir.join("prices.json"),
            identifiers: dir.join("ids.csv"),
        };
        std::fs::write(
            &files.identifiers,
            format!("uuid,scryfallId\nu,{}\n", card_id(0)),
        )?;
        let prices = r#"{"meta": {"date": "2026-12-30"}, "data": {"u": {"paper": {"tcgplayer":
            {"retail": {"normal": {"2026-12-29": 8, "2026-12-30": 9}}}}}}}"#;
        std::fs::write(&files.prices, prices)?;
        Ok(files)
    }
}

/// A deck with three of Card A, on a device that's to get its cards from there.
fn with_new_cards(cx: &mut TestAppContext, setup: Setup) -> (Ui<'_>, Arc<NewCards>, String) {
    let source = Arc::new(NewCards::default());
    let ui = open(
        cx,
        Setup {
            data: Some(|conn| {
                collection::add(conn, &Slot::new(card_id(0)), 2).unwrap();
                let deck = decks::create_deck(conn, "Burn", None).unwrap();
                let slot = decks::Slot::new(Board::Main, card_id(0));
                decks::add_card(conn, &deck.id, &slot, 3).unwrap();
            }),
            cards: Some(source.clone()),
            ..setup
        },
    );
    let deck = ui.db(|c| decks::list_decks(c).unwrap()[0].deck.id.clone());
    (ui, source, deck)
}

#[gpui_kit::test]
fn new_cards_show_up_everywhere(cx: &mut TestAppContext) {
    let setup = Setup {
        signed_in: true,
        ..Setup::default()
    };
    let (mut ui, source, deck) = with_new_cards(cx, setup);
    // Everything is open already, without prices.
    ui.home_tab();
    ui.click_id(("tabs", 5usize));
    ui.sees("no set list yet");
    ui.collection_tab();
    ui.sees("2 copies · $0.00");
    ui.open_deck(&deck);
    ui.open_card(&card_id(0));
    ui.sees("No price history yet");
    ui.sees_no("$9.00");
    assert_eq!(source.take(), [""; 0], "not right at the start");
    ui.wait(5.);
    ui.fake.take();

    ui.wait(6.);
    assert_eq!(source.take(), ["cards", "prices"]);
    ui.sees("$9.00");
    ui.sees_no("No price history yet");
    assert_eq!(ui.card().as_deref(), Some(card_id(0).as_str()));
    ui.press("escape");
    ui.sees("$27.00");
    ui.collection_tab();
    ui.sees("$18.00");
    ui.click_id(("tabs", 5usize));
    assert!(ui.has("set-tst"));
    // There's nothing to tell the server.
    ui.wait(4.);
    assert_eq!(ui.fake.take(), [""; 0]);

    // They're good for a while.
    ui.wait(2. * 3600.);
    assert_eq!(source.take(), [""; 0]);
}

#[gpui_kit::test]
fn new_sets_show_up_on_their_own(cx: &mut TestAppContext) {
    let (mut ui, _, _) = with_new_cards(cx, Setup::default());
    ui.click_id(("tabs", 5usize));
    assert!(!ui.has("set-tst"));
    ui.wait(11.);
    assert!(ui.has("set-tst"));
    ui.click("set-tst");
    ui.sees("$45.00");
}

/// Imports from elsewhere show up without anything being due.
#[gpui_kit::test]
fn what_scrollrack_imports_shows_up(cx: &mut TestAppContext) {
    let (mut ui, source, _) = with_new_cards(cx, Setup::default());
    ui.click_id(("tabs", 5usize));
    assert!(!ui.has("set-tst"));
    let catalog = db::open(ui.dir.join("catalog.sqlite")).unwrap();
    let note = |key: &str, at: i64| {
        let sql = "INSERT OR REPLACE INTO meta VALUES (?1, ?2)";
        catalog.execute(sql, [key, &at.to_string()]).unwrap();
    };
    // Between the start and the first look.
    let sql = "INSERT INTO sets (code, name, set_type, released_at)
               VALUES ('tst', 'Test Set', 'expansion', '2998-01-01')";
    catalog.execute(sql, []).unwrap();
    note("catalog.imported_at", refresh::now());
    note("prices.imported_at", refresh::now());
    ui.wait(11.);
    assert!(ui.has("set-tst"));
    ui.click("set-tst");
    let shown = |ui: &mut Ui| {
        ui.frame();
        let page = ui.app.read_with(ui.cx, |app, _| app.set_page().unwrap());
        page.read_with(ui.cx, |page, _| {
            let set = page.set();
            (set.name.clone(), set.released_at.clone().unwrap())
        })
    };
    assert_eq!(shown(&mut ui), ("Test Set".into(), "2998-01-01".into()));

    // Only the sets, on the page that's open.
    let sql = "UPDATE sets SET name = 'Renamed Set', released_at = '2999-02-01'";
    catalog.execute(sql, []).unwrap();
    note("catalog.sets_imported_at", refresh::now());
    ui.wait(3601.);
    assert_eq!(shown(&mut ui), ("Renamed Set".into(), "2999-02-01".into()));
    assert_eq!(source.take(), [""; 0]);
}

#[gpui_kit::test]
fn a_search_is_done_again_with_new_cards(cx: &mut TestAppContext) {
    let (mut ui, _, _) = with_new_cards(cx, Setup::default());
    ui.click_id(("tabs", 1usize));
    ui.input("card");
    ui.wait(1.);
    assert!(ui.has(&format!("card-{}", card_id(1))) || ui.has(&format!("card-{}", card_id(0))));
    assert!(!ui.has("card-new"));
    ui.wait(10.);
    assert!(ui.has("card-new"));
}

#[gpui_kit::test]
fn card_updates_can_be_turned_off(cx: &mut TestAppContext) {
    let (mut ui, source, _) = with_new_cards(cx, Setup::default());
    ui.click("settings-button");
    ui.click("settings-card-updates");
    assert_eq!(ui.saved("card_updates").as_deref(), Some("off"));
    ui.wait(3. * 3600.);
    assert_eq!(source.take(), [""; 0]);

    // Unless asked.
    ui.sees("None yet.");
    ui.click("settings-update-cards");
    assert_eq!(source.take(), ["cards"]);
    ui.sees("None yet.");
    ui.sees_no("nothing newer");
    ui.click("settings-update-cards");
    assert_eq!(source.take(), ["cards"]);
    ui.sees("There's nothing newer yet.");
    ui.wait(3. * 3600.);
    assert_eq!(source.take(), [""; 0]);
}

#[gpui_kit::test]
fn prices_can_be_updated_at_once(cx: &mut TestAppContext) {
    let (mut ui, source, _) = with_new_cards(cx, Setup::default());
    ui.click("settings-button");
    ui.sees("None yet.");
    // Today's come with the cards.
    ui.click("settings-update-prices");
    assert_eq!(source.take(), ["cards", "prices"]);
    ui.sees("Up to Dec 30, 2026.");
    ui.sees_no("Already updated today.");
    // The history is of the day; there may be newer cards.
    ui.click("settings-update-prices");
    assert_eq!(source.take(), ["cards"]);
    ui.sees("There's nothing newer yet.");
    ui.sees("Already updated today.");
    ui.collection_tab();
    ui.sees("$18.00");
}

#[gpui_kit::test]
fn card_updates_start_when_turned_on(cx: &mut TestAppContext) {
    let (mut ui, source, _) = with_new_cards(cx, Setup::default());
    ui.click("settings-button");
    ui.click("settings-card-updates");
    ui.wait(60.);
    assert_eq!(source.take(), [""; 0]);
    ui.click("settings-card-updates");
    assert_eq!(source.take(), ["cards", "prices"]);
}

#[gpui_kit::test]
fn a_failed_card_update_changes_nothing(cx: &mut TestAppContext) {
    let (mut ui, source, _) = with_new_cards(cx, Setup::default());
    source.offline.store(true, Ordering::SeqCst);
    ui.wait(11.);
    assert_eq!(source.take(), ["cards", "prices"]);
    assert_eq!(ui.notifications(), 0);
    ui.collection_tab();
    ui.sees("2 copies · $0.00");
    ui.click("settings-button");
    ui.sees("Couldn't update the cards: I/O error: no network");
    // Not over and over.
    ui.wait(60.);
    assert_eq!(source.take(), [""; 0]);

    source.offline.store(false, Ordering::SeqCst);
    ui.click("settings-update-cards");
    ui.sees_no("Couldn't update");
    ui.collection_tab();
    ui.sees("$18.00");
}

fn without_catalog(cx: &mut TestAppContext, make: fn(&Path)) -> (Ui<'_>, Arc<NewCards>) {
    let source = Arc::new(NewCards::default());
    let ui = open(
        cx,
        Setup {
            cards: Some(source.clone()),
            no_catalog: Some(make),
            ..Setup::default()
        },
    );
    (ui, source)
}

#[gpui_kit::test]
fn the_first_cards_come_from_the_start_screen(cx: &mut TestAppContext) {
    let (mut ui, source) = without_catalog(cx, |_| {});
    ui.sees("Get the cards to start");
    assert!(!ui.has("settings-button"));
    // Not without being asked.
    ui.wait(2. * 3600.);
    assert_eq!(source.take(), [""; 0]);

    // Says so at once.
    let shows_progress = ui
        .window
        .update(ui.cx, |_, window, cx| {
            window.click(SharedString::from("download-cards"), cx);
            window.render_frame(cx);
            window
                .try_find(SharedString::from("download-progress"))
                .is_some()
        })
        .unwrap();
    assert!(shows_progress);
    ui.frame();
    assert_eq!(source.take(), ["cards"]);
    ui.sees_no("Get the cards to start");
    assert_eq!(ui.tab(), Tab::Decks);
    ui.click_id(("tabs", 1usize));
    ui.input("new");
    ui.wait(1.);
    assert!(ui.has("card-new"));

    // The rest comes on its own.
    ui.wait(10.);
    assert_eq!(source.take(), ["prices"]);
    ui.open_card(&card_id(0));
    ui.sees_no("No price history yet");
    ui.wait(2. * 3600.);
    assert_eq!(source.take(), [""; 0]);
}

#[gpui_kit::test]
fn the_first_download_can_be_tried_again(cx: &mut TestAppContext) {
    let (mut ui, source) = without_catalog(cx, |_| {});
    source.offline.store(true, Ordering::SeqCst);
    ui.click("download-cards");
    ui.sees("Couldn't download the card data: I/O error: no network");
    ui.wait(2. * 3600.);
    assert_eq!(source.take(), ["cards"]);

    source.offline.store(false, Ordering::SeqCst);
    ui.click("download-cards");
    assert_eq!(source.take(), ["cards"]);
    assert_eq!(ui.tab(), Tab::Decks);
    ui.click("settings-button");
    ui.sees_no("Couldn't");
}

#[gpui_kit::test]
fn an_outdated_catalog_is_updated_from_the_start_screen(cx: &mut TestAppContext) {
    let (mut ui, source) = without_catalog(cx, |path| {
        testkit::add_test_cards(&db::create_outdated(path).unwrap());
    });
    // By itself, right at the start.
    ui.wait(1.);
    assert_eq!(source.take(), ["cards"]);
    assert_eq!(ui.tab(), Tab::Decks);
}

#[gpui_kit::test]
fn an_outdated_catalog_can_be_updated_later(cx: &mut TestAppContext) {
    let source = Arc::new(NewCards::default());
    source.offline.store(true, Ordering::SeqCst);
    let releases = Arc::new(Releases::default());
    let setup = Setup {
        cards: Some(source.clone()),
        no_catalog: Some(|path| {
            testkit::add_test_cards(&db::create_outdated(path).unwrap());
        }),
        updates: Some(releases.clone()),
        ..Setup::default()
    };
    let mut ui = open(cx, setup);
    ui.sees("The card data needs an update");
    ui.sees("Couldn't download the card data: I/O error: no network");
    assert_eq!(source.take(), ["cards"]);
    // A newer version of the app may be what it takes. Not without being asked.
    ui.wait(2. * 86400.);
    assert_eq!(source.take(), [""; 0]);
    assert_eq!(releases.take(), [""; 0]);
    ui.click("check-for-updates");
    assert_eq!(releases.take(), ["fetch"]);
    ui.sees("You have the latest version.");

    source.offline.store(false, Ordering::SeqCst);
    ui.click("download-cards");
    assert_eq!(ui.tab(), Tab::Decks);
}

#[gpui_kit::test]
fn a_broken_catalog_is_left_alone(cx: &mut TestAppContext) {
    let (mut ui, _) = without_catalog(cx, |path| {
        std::fs::write(path, "This is something else entirely.".repeat(200)).unwrap();
    });
    ui.sees("Couldn't open the card catalog");
    assert!(!ui.has("download-cards"));
}

// ---------------------------------------------------------------------------
// Updates of the app

/// The releases on GitHub, and Velopack.
#[derive(Default)]
struct Releases {
    /// The latest version, if it's newer than this one.
    latest: Mutex<Option<&'static str>>,
    waiting: Mutex<Option<String>>,
    offline: AtomicBool,
    /// Another copy of the app is open.
    open_twice: AtomicBool,
    /// What was done, in order.
    log: Mutex<Vec<&'static str>>,
}

impl Releases {
    fn publish(&self, version: &'static str) {
        *self.latest.lock().unwrap() = Some(version);
    }

    /// What was done since the last call.
    fn take(&self) -> Vec<&'static str> {
        std::mem::take(&mut self.log.lock().unwrap())
    }
}

impl updates::Source for Releases {
    fn waiting(&self) -> Option<String> {
        self.waiting.lock().unwrap().clone()
    }

    fn fetch(&self, stage: &mut dyn FnMut(updates::Stage)) -> Result<Option<String>, String> {
        self.log.lock().unwrap().push("fetch");
        let latest = *self.latest.lock().unwrap();
        if let Some(version) = latest {
            stage(updates::Stage::Downloading(50));
            if !self.offline.load(Ordering::SeqCst) {
                *self.waiting.lock().unwrap() = Some(version.to_string());
            }
        }
        match self.offline.load(Ordering::SeqCst) {
            true => Err("no network".to_string()),
            false => Ok(self.waiting()),
        }
    }

    fn install(&self) -> Result<(), String> {
        self.log.lock().unwrap().push("install");
        match self.open_twice.load(Ordering::SeqCst) {
            true => Err("Scroll Rack is open more than once.".to_string()),
            false => Ok(()),
        }
    }
}

fn with_releases(cx: &mut TestAppContext, setup: Setup) -> (Ui<'_>, Arc<Releases>) {
    let releases = Arc::new(Releases::default());
    let mut ui = open(
        cx,
        Setup {
            updates: Some(releases.clone()),
            ..setup
        },
    );
    // For all of the settings.
    ui.resize(1280., 1400.);
    (ui, releases)
}

const HOUR: f32 = 3600.;

#[gpui_kit::test]
fn a_new_version_only_takes_a_restart(cx: &mut TestAppContext) {
    let (mut ui, releases) = with_releases(cx, Setup::default());
    releases.publish("0.2.0");
    ui.wait(5.);
    assert_eq!(releases.take(), [""; 0], "not right at the start");
    assert!(!ui.has("update-ready"));
    ui.wait(11.);
    assert_eq!(releases.take(), ["fetch"]);
    assert!(ui.has("update-ready"));
    assert_eq!(ui.notifications(), 0);
    ui.click("settings-button");
    ui.sees("Version 0.2.0 is ready.");

    // Nothing is installed without being asked.
    ui.wait(2. * HOUR);
    assert_eq!(releases.take(), [""; 0]);
    ui.click("update-ready");
    assert_eq!(releases.take(), ["install"]);
    assert_eq!(ui.notifications(), 0);
}

#[gpui_kit::test]
fn new_versions_are_looked_for_every_day(cx: &mut TestAppContext) {
    let (mut ui, releases) = with_releases(cx, Setup::default());
    ui.wait(16.);
    assert_eq!(releases.take(), ["fetch"]);
    assert!(!ui.has("update-ready"));
    ui.click("settings-button");
    ui.sees("You have the latest version.");
    for _ in 0..23 {
        ui.wait(HOUR);
    }
    assert_eq!(releases.take(), [""; 0]);
    releases.publish("0.2.0");
    ui.wait(HOUR);
    assert_eq!(releases.take(), ["fetch"]);
    assert!(ui.has("update-ready"));

    // Also while one waits: there may be an even newer one.
    releases.publish("0.3.0");
    for _ in 0..24 {
        ui.wait(HOUR);
    }
    assert_eq!(releases.take(), ["fetch"]);
    ui.sees("Version 0.3.0 is ready.");
}

#[gpui_kit::test]
fn a_failed_app_update_is_quiet(cx: &mut TestAppContext) {
    let (mut ui, releases) = with_releases(cx, Setup::default());
    releases.offline.store(true, Ordering::SeqCst);
    ui.wait(16.);
    assert_eq!(releases.take(), ["fetch"]);
    assert_eq!(ui.notifications(), 0);
    assert!(!ui.has("update-ready"));
    ui.sees_no("no network");
    ui.click("settings-button");
    ui.sees("Couldn't check for updates: no network.");
    releases.publish("0.2.0");
    ui.click("settings-update-app");
    ui.sees("Couldn't download the update: no network.");
    assert_eq!(releases.take(), ["fetch"]);

    // Tried again before the next day.
    releases.offline.store(false, Ordering::SeqCst);
    ui.wait(HOUR);
    ui.wait(HOUR);
    assert_eq!(releases.take(), ["fetch"]);
    assert!(ui.has("update-ready"));
    ui.sees_no("Couldn't");
}

#[gpui_kit::test]
fn app_updates_can_be_turned_off(cx: &mut TestAppContext) {
    let setup = Setup {
        data: Some(|conn| settings::set(conn, "app_updates", "off").unwrap()),
        ..Setup::default()
    };
    let (mut ui, releases) = with_releases(cx, setup);
    releases.publish("0.2.0");
    for _ in 0..30 {
        ui.wait(HOUR);
    }
    assert_eq!(releases.take(), [""; 0]);
    ui.click("settings-button");
    ui.sees("GitHub is only contacted when you check yourself.");
    ui.click("settings-update-app");
    assert_eq!(releases.take(), ["fetch"]);
    ui.sees("Version 0.2.0 is ready.");

    // On again, it goes on as before.
    ui.wait(30. * HOUR);
    assert_eq!(releases.take(), [""; 0]);
    ui.click("settings-app-updates");
    assert_eq!(ui.saved("app_updates").as_deref(), Some("on"));
    assert_eq!(releases.take(), ["fetch"]);
    ui.click("settings-app-updates");
    assert_eq!(ui.saved("app_updates").as_deref(), Some("off"));
    ui.wait(30. * HOUR);
    assert_eq!(releases.take(), [""; 0]);
}

#[gpui_kit::test]
fn a_build_that_isnt_installed_has_no_updates(cx: &mut TestAppContext) {
    let mut ui = open(cx, Setup::default());
    ui.click("settings-button");
    ui.sees("This copy doesn't update itself.");
    assert!(!ui.has("settings-update-app"));
    assert!(!ui.has("settings-app-updates"));
}

#[gpui_kit::test]
fn an_update_from_before_can_still_be_installed(cx: &mut TestAppContext) {
    let releases = Arc::new(Releases::default());
    *releases.waiting.lock().unwrap() = Some("0.2.0".into());
    releases.open_twice.store(true, Ordering::SeqCst);
    let setup = Setup {
        updates: Some(releases.clone()),
        ..Setup::default()
    };
    let mut ui = open(cx, setup);
    assert!(ui.has("update-ready"));
    // The other one could lose something.
    ui.click("update-ready");
    assert_eq!(releases.take(), ["install"]);
    assert_eq!(ui.notifications(), 1);
    releases.open_twice.store(false, Ordering::SeqCst);
    ui.click("update-ready");
    assert_eq!(releases.take(), ["install"]);
    assert_eq!(ui.notifications(), 1);
}

#[gpui_kit::test]
fn too_old_to_sync_gets_the_update(cx: &mut TestAppContext) {
    let setup = Setup {
        signed_in: true,
        ..Setup::default()
    };
    let (mut ui, releases) = with_releases(cx, setup);
    ui.wait(16.);
    assert_eq!(releases.take(), ["fetch"]);
    ui.fake.set(|s| s.refuse = Some(ErrorCode::UpdateRequired));
    ui.wait(61.);
    // Right away, and more often than usual until it's there.
    assert_eq!(releases.take(), ["fetch"]);
    ui.open_account();
    ui.sees("This version of Scroll Rack is too old to sync. The update is on its way.");
    assert!(!ui.has("account-update"));
    releases.publish("0.2.0");
    ui.wait(HOUR);
    ui.wait(HOUR);
    assert_eq!(releases.take(), ["fetch"]);
    ui.sees("too old to sync. Restart it to get the new one.");
    ui.click("account-update");
    assert_eq!(releases.take(), ["install"]);
}

#[gpui_kit::test]
fn too_old_to_sync_can_check_by_hand(cx: &mut TestAppContext) {
    let setup = Setup {
        signed_in: true,
        data: Some(|conn| settings::set(conn, "app_updates", "off").unwrap()),
        ..Setup::default()
    };
    let (mut ui, releases) = with_releases(cx, setup);
    ui.fake.set(|s| s.refuse = Some(ErrorCode::UpdateRequired));
    ui.wait(61.);
    ui.wait(2. * HOUR);
    assert_eq!(releases.take(), [""; 0]);
    ui.open_account();
    ui.sees("too old to sync. There should be a new one.");
    releases.publish("0.2.0");
    ui.click("account-update");
    assert_eq!(releases.take(), ["fetch"]);
    ui.sees("Restart it to get the new one.");
}

#[gpui_kit::test]
fn too_old_to_sign_in_gets_the_update(cx: &mut TestAppContext) {
    let (mut ui, releases) = with_releases(cx, Setup::default());
    ui.wait(16.);
    assert_eq!(releases.take(), ["fetch"]);
    releases.publish("0.2.0");
    ui.fake
        .set(|s| s.refuse_codes = Some(ErrorCode::UpdateRequired));
    ui.open_account();
    ui.input(EMAIL);
    ui.click("account-send-code");
    assert_eq!(releases.take(), ["fetch"]);
    // The title bar, and the button there, is covered.
    assert!(!ui.has("update-ready"));
    ui.sees("too old to sync. Restart it to get the new one.");
    ui.click("account-update");
    assert_eq!(releases.take(), ["install"]);
}

#[gpui_kit::test]
fn a_database_that_cant_be_opened_can_wait_for_an_update(cx: &mut TestAppContext) {
    let setup = Setup {
        broken_user: true,
        ..Setup::default()
    };
    let (mut ui, releases) = with_releases(cx, setup);
    // Also on Home, which would look as if there were no decks.
    for tab in [2usize, 0] {
        ui.click_id(("tabs", tab));
        assert!(ui.has("check-for-updates"), "{tab}");
    }
    // The switch is in that database, so it isn't known to be on.
    for _ in 0..30 {
        ui.wait(HOUR);
    }
    assert_eq!(releases.take(), [""; 0]);
    ui.click("check-for-updates");
    ui.sees("You have the latest version.");
    releases.publish("0.2.0");
    ui.click("check-for-updates");
    assert_eq!(releases.take(), ["fetch", "fetch"]);
    ui.sees("Version 0.2.0 is ready.");
    assert!(ui.has("update-ready"));
    ui.click("check-for-updates");
    assert_eq!(releases.take(), ["install"]);
}

/// Restarting for an update is quicker than saving in the background can be.
#[gpui_kit::test]
fn settings_are_saved_on_the_way_out(cx: &mut TestAppContext) {
    let ui = open(cx, Setup::default());
    ui.user.queue_settings([("accent", "green".to_string())]);
    ui.cx.update(|cx| cx.shutdown());
    assert_eq!(ui.saved("accent").as_deref(), Some("green"));
}

#[gpui_kit::test]
fn the_update_button_fits(cx: &mut TestAppContext) {
    let (mut ui, releases) = with_releases(cx, Setup::default());
    releases.publish("0.2.0");
    ui.wait(16.);
    for tab in 0..6usize {
        ui.click_id(("tabs", tab));
        for width in [app::MIN_WINDOW_WIDTH, 1299., 1300., 2000.] {
            ui.resize(width, 700.);
            let button = ui.bounds(SharedString::from("update-ready"));
            let settings = ui.bounds(SharedString::from("settings-button"));
            let last_tab = ui.bounds(("tabs", 5usize));
            assert!(button.right() <= settings.left(), "{tab} at {width}");
            assert!(last_tab.right() <= button.left(), "{tab} at {width}");
            if tab == 1 {
                // What's left of the row is the search box's, see `title_bar`.
                let start = f32::from(ui.bounds(("tabs", 0usize)).left()) + app::TITLE_BAR_SIDE;
                let room = f32::from(button.left()) - start - 160. - 16.;
                assert!(room >= 200., "{room} for the search box at {width}");
            }
        }
    }
}
