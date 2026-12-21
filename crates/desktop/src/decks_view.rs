//! The Decks tab: a grid of deck tiles (cover art, name, format, counts,
//! color identity) with New / Import, and Rename / Duplicate / Delete on
//! each tile.

use gpui_kit::component::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, Context, ElementId, Entity, EventEmitter, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Task, Window, div, img, px,
};
use mooligan_core::decks::DeckSummary;

use crate::dialogs::{self, FormEvent, ImportTarget};
use crate::image_cache::{ImageKey, ImageSize, ImageState, ImageStore, LruImageCache};
use crate::mana;
use crate::ui;
use crate::user_data::{Revision, UserData, run, run_in};

const TILE_WIDTH: f32 = 260.;
/// Scryfall art crops are about 626×457.
pub const ART_ASPECT: f32 = 457. / 626.;

pub enum DecksEvent {
    Open(String),
}

enum State {
    Loading,
    Loaded(Vec<DeckSummary>),
    Failed(SharedString),
}

pub struct DecksView {
    user: UserData,
    state: State,
    revision: u64,
    load: Option<Task<()>>,
    images: Entity<ImageStore>,
    decoded: Entity<LruImageCache>,
}

impl EventEmitter<DecksEvent> for DecksView {}

impl DecksView {
    pub fn new(user: UserData, decoded: Entity<LruImageCache>, cx: &mut Context<Self>) -> Self {
        let images = ImageStore::global(cx);
        cx.observe(&images, |_, _, cx| cx.notify()).detach();
        cx.observe(&Revision::global(cx), |this: &mut Self, revision, cx| {
            let decks = revision.read(cx).decks;
            if decks != this.revision {
                this.revision = decks;
                this.reload(cx);
            }
        })
        .detach();
        let mut this = Self {
            user,
            state: State::Loading,
            revision: Revision::current(cx).decks,
            load: None,
            images,
            decoded,
        };
        this.reload(cx);
        this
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
            Some(None),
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

    fn rename(&mut self, deck: &DeckSummary, window: &mut Window, cx: &mut Context<Self>) {
        let user = self.user.clone();
        let id = deck.deck.id.clone();
        let shown = deck.deck.name.clone();
        let this = cx.entity().downgrade();
        dialogs::open_name_dialog(
            "Rename deck",
            "Rename",
            &deck.deck.name,
            None,
            window,
            cx,
            move |name, _, window, cx| {
                // Writing the old name back could undo a rename that came in
                // from another device.
                if name == shown {
                    return;
                }
                let (user, id) = (user.clone(), id.clone());
                let _ = this.update(cx, |_, cx| {
                    write(window, cx, move || user.rename_deck(&id, &name).map(drop))
                });
            },
        );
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

    fn render_tile(&mut self, deck: &DeckSummary, cx: &mut Context<Self>) -> AnyElement {
        let width = px(TILE_WIDTH);
        let art_height = width * ART_ASPECT;
        let id = deck.deck.id.clone();
        let cover = cover(deck, &self.images, &self.decoded, cx);
        let theme = cx.theme();
        let open =
            |id: String| cx.listener(move |_, _, _, cx| cx.emit(DecksEvent::Open(id.clone())));
        let menu_deck = deck.clone();
        let this = cx.entity().downgrade();
        v_flex()
            .w(width)
            .flex_none()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .overflow_hidden()
            .shadow_xs()
            .child(
                div()
                    .id(ElementId::Name(format!("deck-art-{id}").into()))
                    .w(width)
                    .h(art_height)
                    .cursor_pointer()
                    .on_click(open(id.clone()))
                    .child(cover),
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
                            .cursor_pointer()
                            .on_click(open(id.clone()))
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child(deck.deck.name.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .truncate()
                                    .child(facts(deck)),
                            ),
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
                                .item(item("Rename…", Self::rename))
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
pub fn facts(deck: &DeckSummary) -> String {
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

/// The top of a deck's tile: its art and colors. Fills its container, which
/// should have the proportions [`ART_ASPECT`].
pub fn cover(
    deck: &DeckSummary,
    images: &Entity<ImageStore>,
    decoded: &Entity<LruImageCache>,
    cx: &mut App,
) -> impl IntoElement + use<> {
    let image = deck.cover_image.as_deref().map(|url| {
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
                .child(if deck.cover_image.is_some() {
                    ""
                } else {
                    "Empty deck"
                }),
        )
        .children(picture)
        .child(
            div()
                .absolute()
                .bottom_2()
                .left_2()
                .px_1()
                .py(px(3.))
                .rounded_full()
                .bg(gpui_kit::black().opacity(0.45))
                .child(mana::color_pips(deck.color_identity, 15.)),
        )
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
            .child(
                Button::new("import-deck")
                    .outline()
                    .small()
                    .label("Import…")
                    .on_click(cx.listener(|this, _, window, cx| this.import(window, cx))),
            )
            .child(
                Button::new("new-deck")
                    .primary()
                    .small()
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
                let tiles: Vec<AnyElement> = decks.iter().map(|d| self.render_tile(d, cx)).collect();
                div()
                    .id("deck-grid")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(
                        div()
                            .px_5()
                            .pb_5()
                            .flex()
                            .flex_wrap()
                            .gap_4()
                            .children(tiles),
                    )
                    .into_any_element()
            }
        };
        v_flex().size_full().child(header).child(body)
    }
}

fn message(text: impl Into<SharedString>, cx: &App) -> AnyElement {
    div()
        .p_5()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
        .into_any_element()
}
