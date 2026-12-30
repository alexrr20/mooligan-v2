//! The Decks tab: a grid of deck tiles (cover art, name, format, counts,
//! color identity) with New / Import, and Rename / Duplicate / Delete on
//! each tile.

use gpui_kit::component::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, DismissEvent, Div, ElementId, Entity, EventEmitter,
    FontWeight, InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Rems, Render,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, Task,
    TestSupportExt as _, Window, div, img, px, rems,
};
use scrollrack_core::decks::DeckSummary;

use crate::buildable_view::DeckSource;
use crate::deck_name::DeckNameEdit;
use crate::deck_stats;
use crate::dialogs::{self, FormEvent, ImportTarget};
use crate::friends::Friends;
use crate::image_cache::{ImageKey, ImageSize, ImageState, ImageStore, LruImageCache};
use crate::mana;
use crate::preferences::Preferences;
use crate::ui;
use crate::user_data::{Revision, UserData, run, run_in};

/// The least width of a deck.
const TILE_WIDTH: f32 = 260.;
const TILE_GAP: f32 = 16.;
/// On either side of the decks.
const PADDING: f32 = 20.;
/// Scryfall art crops are about 626×457.
pub(crate) const ART_ASPECT: f32 = 457. / 626.;
/// The deck's name, on its tile.
const NAME_SIZE: Rems = rems(0.875);

pub enum DecksEvent {
    Open(String),
    /// Look for decks to build.
    Build,
    /// Look at public decks.
    Public,
}

enum State {
    Loading,
    Loaded(Vec<DeckSummary>),
    Failed(SharedString),
}

pub struct DecksView {
    user: UserData,
    /// For how the public ones are doing.
    friends: Entity<Friends>,
    state: State,
    revision: u64,
    load: Option<Task<()>>,
    /// The name of a deck, while it's being changed.
    renaming: Option<Entity<DeckNameEdit>>,
    width: Pixels,
    images: Entity<ImageStore>,
    decoded: Entity<LruImageCache>,
}

impl EventEmitter<DecksEvent> for DecksView {}

impl DecksView {
    pub fn new(
        user: UserData,
        friends: Entity<Friends>,
        decoded: Entity<LruImageCache>,
        cx: &mut Context<Self>,
    ) -> Self {
        let images = ImageStore::global(cx);
        cx.observe(&images, |_, _, cx| cx.notify()).detach();
        cx.observe(&friends, |_, _, cx| cx.notify()).detach();
        cx.observe(&Revision::global(cx), |this: &mut Self, revision, cx| {
            let decks = revision.read(cx).decks;
            if decks != this.revision {
                this.revision = decks;
                this.reload(cx);
            }
        })
        .detach();
        Revision::on_catalog(cx, |this: &mut Self, cx| this.reload(cx)).detach();
        let mut this = Self {
            user,
            friends,
            state: State::Loading,
            revision: Revision::current(cx).decks,
            load: None,
            renaming: None,
            width: px(0.),
            images,
            decoded,
        };
        this.reload(cx);
        this
    }

    /// The width the page gets, which decides its columns.
    pub fn set_width(&mut self, width: Pixels) {
        self.width = width;
    }

    #[cfg(test)]
    pub fn names(&self) -> Vec<String> {
        match &self.state {
            State::Loaded(decks) => decks.iter().map(|d| d.deck.name.clone()).collect(),
            _ => panic!("no decks loaded"),
        }
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let user = self.user.clone();
        self.load = Some(run(
            cx,
            move || user.list_decks(),
            |this, result, cx| {
                if let Some(edit) = this.renaming.clone() {
                    let id = edit.read(cx).deck_id();
                    if let Ok(decks) = &result
                        && !decks.iter().any(|d| d.deck.id == id)
                    {
                        edit.update(cx, |edit, cx| edit.close(cx));
                    } else if edit.read(cx).is_saved() {
                        this.renaming = None;
                    }
                }
                this.state = match result {
                    Ok(decks) => State::Loaded(decks),
                    Err(e) => State::Failed(e.into()),
                };
                cx.notify();
            },
        ));
    }

    pub fn new_deck(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let user = self.user.clone();
        let this = cx.entity().downgrade();
        dialogs::open_name_dialog(
            "New deck",
            "Create",
            "",
            Some(Preferences::current(cx).format),
            window,
            cx,
            move |name, format, window, cx| {
                let user = user.clone();
                let _ = this.update(cx, |_, cx| {
                    run_in(
                        window,
                        cx,
                        move || user.create_deck(&name, format),
                        |_, result, window, cx| match result {
                            Ok(deck) => {
                                Revision::decks_changed(cx);
                                cx.emit(DecksEvent::Open(deck.id));
                            }
                            Err(e) => ui::notify_error(e, window, cx),
                        },
                    )
                    .detach();
                });
            },
        );
    }

    fn import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_import(window, cx);
    }

    /// Open the import dialog; returns the form (for `--import-deck`).
    pub fn open_import(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<dialogs::ImportForm> {
        let this = cx.entity().downgrade();
        dialogs::open_import(
            self.user.clone(),
            ImportTarget::NewDeck,
            window,
            cx,
            move |event, _, cx| match event {
                FormEvent::OpenDeck(id) => {
                    let _ = this.update(cx, |_, cx| cx.emit(DecksEvent::Open(id.clone())));
                }
            },
        )
    }

    /// Edit the name on the deck's tile.
    fn rename(&mut self, deck: &DeckSummary, window: &mut Window, cx: &mut Context<Self>) {
        let (user, deck) = (self.user.clone(), &deck.deck);
        let edit =
            cx.new(|cx| DeckNameEdit::new(user, &deck.id, &deck.name, NAME_SIZE, window, cx));
        cx.subscribe(&edit, |this, edit, _: &DismissEvent, cx| {
            if this.renaming.as_ref() == Some(&edit) {
                this.renaming = None;
                cx.notify();
            }
        })
        .detach();
        self.renaming = Some(edit);
        cx.notify();
    }

    fn duplicate(&mut self, deck: &DeckSummary, window: &mut Window, cx: &mut Context<Self>) {
        let user = self.user.clone();
        let id = deck.deck.id.clone();
        let this = cx.entity().downgrade();
        dialogs::open_name_dialog(
            "Duplicate deck",
            "Duplicate",
            &format!("{} (copy)", deck.deck.name),
            None,
            window,
            cx,
            move |name, _, window, cx| {
                let (user, id) = (user.clone(), id.clone());
                let _ = this.update(cx, |_, cx| {
                    write(window, cx, move || {
                        user.duplicate_deck(&id, &name).map(drop)
                    })
                });
            },
        );
    }

    fn delete(&mut self, deck: &DeckSummary, window: &mut Window, cx: &mut Context<Self>) {
        let user = self.user.clone();
        let id = deck.deck.id.clone();
        let this = cx.entity().downgrade();
        dialogs::confirm(
            format!("Delete “{}”?", deck.deck.name),
            "The deck and its card list will be deleted.",
            "Delete",
            window,
            cx,
            move |window, cx| {
                let (user, id) = (user.clone(), id.clone());
                let _ = this.update(cx, |_, cx| write(window, cx, move || user.delete_deck(&id)));
            },
        );
    }

    fn render_tile(
        &mut self,
        deck: &DeckSummary,
        width: Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let art_height = width * ART_ASPECT;
        let id = deck.deck.id.clone();
        let cover = deck_cover(deck, &self.images, &self.decoded, cx);
        let friends = self.friends.read(cx);
        let public = (deck.deck.public && friends.signed_in()).then(|| {
            let stats = friends.snapshot().and_then(|s| s.decks.get(&id)).copied();
            deck_stats::on_art(
                ElementId::Name(format!("deck-public-{id}").into()),
                true,
                stats,
            )
        });
        let theme = cx.theme();
        let open =
            |id: String| cx.listener(move |_, _, _, cx| cx.emit(DecksEvent::Open(id.clone())));
        let renaming = (self.renaming.clone()).filter(|edit| edit.read(cx).deck_id() == id);
        let menu_deck = deck.clone();
        let this = cx.entity().downgrade();
        v_flex()
            .min_w_0()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .overflow_hidden()
            .shadow_xs()
            .child(
                div()
                    .id(ElementId::Name(format!("deck-art-{id}").into()))
                    .relative()
                    .w_full()
                    .h(art_height)
                    .cursor_pointer()
                    .on_click(open(id.clone()))
                    .child(cover)
                    .children(public),
            )
            .child(
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .child(
                        v_flex()
                            .id(ElementId::Name(format!("deck-name-{id}").into()))
                            .flex_1()
                            .min_w_0()
                            .map(|s| match renaming {
                                // A click there is for the text.
                                Some(edit) => s.child(edit),
                                None => s.cursor_pointer().on_click(open(id.clone())).child(
                                    div()
                                        .text_size(NAME_SIZE)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .truncate()
                                        .child(deck.deck.name.clone()),
                                ),
                            })
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .truncate()
                                    .child(facts(deck)),
                            )
                            .test_support(),
                    )
                    .child(
                        Button::new(ElementId::Name(format!("deck-menu-{id}").into()))
                            .icon(IconName::Ellipsis)
                            .ghost()
                            .small()
                            .dropdown_menu(move |menu, _, _| {
                                let item = |label: &'static str,
                                            action: fn(
                                    &mut DecksView,
                                    &DeckSummary,
                                    &mut Window,
                                    &mut Context<DecksView>,
                                )| {
                                    let this = this.clone();
                                    let deck = menu_deck.clone();
                                    PopupMenuItem::new(label).on_click(move |_, window, cx| {
                                        let _ = this
                                            .update(cx, |this, cx| action(this, &deck, window, cx));
                                    })
                                };
                                menu.item(item("Open", |_, deck, _, cx| {
                                    cx.emit(DecksEvent::Open(deck.deck.id.clone()))
                                }))
                                .item(item("Rename", Self::rename))
                                .item(item("Duplicate…", Self::duplicate))
                                .separator()
                                .item(item("Delete…", Self::delete))
                            }),
                    ),
            )
            .into_any_element()
    }
}

/// A deck's format and size, on one line.
fn facts(deck: &DeckSummary) -> String {
    let format = ui::format_name(deck.deck.format.as_deref());
    let mut facts = format!(
        "{format} · {}",
        ui::plural(deck.main_count, "card", "cards")
    );
    if deck.sideboard_count > 0 {
        facts.push_str(&format!(" · {} side", deck.sideboard_count));
    }
    facts
}

/// A deck's tile to look at and click, without the menu of those in the Decks
/// tab. `prefix` sets its id apart from other views' tiles.
pub fn small_tile(
    prefix: &str,
    deck: &DeckSummary,
    width: Pixels,
    images: &Entity<ImageStore>,
    decoded: &Entity<LruImageCache>,
    cx: &mut App,
) -> Stateful<Div> {
    let cover = deck_cover(deck, images, decoded, cx);
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    v_flex()
        .id(ElementId::Name(format!("{prefix}-{}", deck.deck.id).into()))
        .w(width)
        .flex_none()
        .rounded(theme.radius_lg)
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
        .shadow_xs()
        .cursor_pointer()
        .hover(|s| s.border_color(muted.opacity(0.6)))
        .child(div().w_full().h((width - px(2.)) * ART_ASPECT).child(cover))
        .child(
            v_flex()
                .px_3()
                .py_2()
                .child(
                    div()
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(deck.deck.name.clone()),
                )
                .child(
                    div()
                        .truncate()
                        .text_xs()
                        .text_color(muted)
                        .child(facts(deck)),
                ),
        )
}

fn deck_cover(
    deck: &DeckSummary,
    images: &Entity<ImageStore>,
    decoded: &Entity<LruImageCache>,
    cx: &mut App,
) -> impl IntoElement + use<> {
    let art = deck.cover_image.as_deref();
    let colors = Some(deck.color_identity);
    cover(art, colors, "Empty deck", images, decoded, cx)
}

/// The top of a deck's tile: its art, or `none` if it has none, and its colors if
/// they're known.
/// Fills its container, which should have the proportions [`ART_ASPECT`].
pub(crate) fn cover(
    art: Option<&str>,
    color_identity: Option<u8>,
    none: &'static str,
    images: &Entity<ImageStore>,
    decoded: &Entity<LruImageCache>,
    cx: &mut App,
) -> impl IntoElement + use<> {
    let image = art.map(|url| {
        let key = ImageKey::new(&art_key(url), 0, ImageSize::ArtCrop);
        images.update(cx, |store, _| store.request(&key, url))
    });
    let theme = cx.theme();
    let picture = match image {
        Some(ImageState::Ready(path)) => Some(
            img(path)
                .image_cache(decoded)
                .absolute()
                .inset_0()
                .size_full()
                .rounded_t(theme.radius_lg),
        ),
        _ => None,
    };
    div()
        .relative()
        .size_full()
        .rounded_t(theme.radius_lg)
        .bg(theme.muted)
        .child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme.muted_foreground)
                .text_sm()
                .child(if art.is_some() { "" } else { none }),
        )
        .children(picture)
        .children(color_identity.map(|colors| {
            div()
                .absolute()
                .bottom_2()
                .left_2()
                .px_1()
                .py(px(3.))
                .rounded_full()
                .bg(gpui_kit::black().opacity(0.45))
                .child(mana::color_pips(colors, 15.))
        }))
}

/// Run a write in the background, then refresh deck views or say why it
/// failed.
fn write<V: 'static>(
    window: &mut Window,
    cx: &mut Context<V>,
    work: impl FnOnce() -> Result<(), String> + Send + 'static,
) {
    run_in(window, cx, work, |_, result, window, cx| {
        Revision::decks_changed(cx);
        if let Err(e) = result {
            ui::notify_error(e, window, cx);
        }
    })
    .detach();
}

/// A stable cache key for an image URL (deck covers have no printing id at
/// hand).
pub fn art_key(url: &str) -> String {
    // Scryfall image URLs end in `/<face>/<uuid>.jpg?...`; the uuid is the
    // printing's id, which is a fine key.
    url.rsplit('/')
        .next()
        .and_then(|f| f.split(['.', '?']).next())
        .filter(|s| !s.is_empty())
        .unwrap_or(url)
        .to_string()
}

impl Render for DecksView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = h_flex()
            .px_5()
            .pt_4()
            .pb_3()
            .gap_2()
            .items_center()
            .child(
                div()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Decks"),
            )
            .children(match &self.state {
                State::Loaded(decks) => Some(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("{}", decks.len())),
                ),
                _ => None,
            })
            .child(div().flex_1())
            .when(self.friends.read(cx).signed_in(), |bar| {
                bar.child(
                    ui::button("public-decks")
                        .outline()
                        .label("Public decks")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(DecksEvent::Public))),
                )
            })
            .when(cx.has_global::<DeckSource>(), |bar| {
                bar.child(
                    ui::button("build-deck")
                        .outline()
                        .label("Find decks to build")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(DecksEvent::Build))),
                )
            })
            .child(
                ui::button("import-deck")
                    .outline()
                    .label("Import…")
                    .on_click(cx.listener(|this, _, window, cx| this.import(window, cx))),
            )
            .child(
                ui::button("new-deck")
                    .primary()
                    .icon(IconName::Plus)
                    .label("New deck")
                    .on_click(cx.listener(|this, _, window, cx| this.new_deck(window, cx))),
            );

        let body = match &self.state {
            State::Loading => message("Loading decks…", cx),
            State::Failed(e) => message(format!("Couldn't load decks: {e}"), cx),
            State::Loaded(decks) if decks.is_empty() => v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child("No decks yet"))
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child("Create an empty deck, or paste a list from Arena, MTGO or a deck site."),
                )
                .into_any_element(),
            State::Loaded(decks) => {
                let decks = decks.clone();
                let (columns, width) = columns(self.width);
                let tiles: Vec<AnyElement> = (decks.iter())
                    .map(|d| self.render_tile(d, width, cx))
                    .collect();
                div()
                    .id("deck-grid")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(
                        grid(columns)
                            .px(px(PADDING))
                            .pb_5()
                            .children(tiles),
                    )
                    .into_any_element()
            }
        };
        v_flex().size_full().child(header).child(body)
    }
}

/// How many decks go next to each other on a page this wide, and how wide each is
/// for them to fill it.
pub(crate) fn columns(page: Pixels) -> (usize, Pixels) {
    let width = f32::from(page) - 2. * PADDING;
    let columns = ui::columns(width, TILE_WIDTH, TILE_GAP);
    (columns, px(ui::column_width(width, columns, TILE_GAP)))
}

/// For decks in that many columns.
pub(crate) fn grid(columns: usize) -> Div {
    div().grid().grid_cols(columns as u16).gap(px(TILE_GAP))
}

fn message(text: impl Into<SharedString>, cx: &App) -> AnyElement {
    div()
        .p_5()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
        .into_any_element()
}
