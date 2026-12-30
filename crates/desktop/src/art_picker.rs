//! The dialog for picking the art of a card, as the profile's avatar or
//! banner, or a deck's. Before anything is searched it suggests the user's own
//! cards, or the deck's.

use std::cell::Cell;
use std::ops::Range;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, WindowExt as _, h_flex, label::Label, v_flex};
use gpui_kit::{
    AnyElement, App, AppContext as _, Bounds, Context, Corners, ElementId, Entity, ImageCache as _,
    Img, InteractiveElement as _, IntoElement, ObjectFit, ParentElement as _, Pixels, Render, Role,
    ScrollStrategy, SharedString, StatefulInteractiveElement as _, Styled as _, StyledImage as _,
    Subscription, Task, TestSupportExt as _, UniformListScrollHandle, Window, canvas, div, img, px,
    uniform_list,
};
use scrollrack_core::art::Art;

use crate::image_cache::{ImageKey, ImageSize, ImageState, ImageStore, LruImageCache};
use crate::sync::Picture;
use crate::ui::{self, DialogPresentation as _, muted};
use crate::user_data::{UserData, run};

const DEBOUNCE: Duration = Duration::from_millis(200);
/// Illustrations listed at most.
const LIMIT: usize = 120;
const COLUMNS: usize = 4;
const GAP: f32 = 12.;
const ART_HEIGHT: f32 = 122.;
/// A row with its captions and the gap below.
const ROW_HEIGHT: f32 = ART_HEIGHT + 40. + GAP;
/// The list is this tall where the window allows it.
const LIST_HEIGHT: f32 = 2.5 * ROW_HEIGHT;
/// The rest of the dialog, and the room around it.
const AROUND_LIST: f32 = 300.;

/// Called with the printing picked, or `None` to go without a picture.
type PickFn = dyn Fn(Option<String>, &mut Window, &mut App);

/// What the art is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Purpose {
    Profile(Picture),
    /// The banner of the deck with this id.
    Deck(String),
}

impl Purpose {
    fn title(&self) -> &'static str {
        match self {
            Purpose::Profile(Picture::Avatar) => "Choose an avatar",
            Purpose::Profile(Picture::Banner) | Purpose::Deck(_) => "Choose a banner",
        }
    }

    /// Says what going without a pick does.
    fn remove_label(&self) -> &'static str {
        match self {
            Purpose::Profile(Picture::Avatar) => "Remove avatar",
            Purpose::Profile(Picture::Banner) => "Remove banner",
            Purpose::Deck(_) => "Use the default",
        }
    }

    fn deck(&self) -> Option<&str> {
        match self {
            Purpose::Profile(_) => None,
            Purpose::Deck(id) => Some(id),
        }
    }
}

pub struct ArtPicker {
    user: UserData,
    purpose: Purpose,
    /// The printing picked before.
    current: Option<String>,
    query: Entity<InputState>,
    /// What was found last, and the query it's for; `None` until loaded.
    found: Option<(SharedString, Vec<Art>)>,
    /// Why the query typed can't be searched; what was found before stays.
    error: Option<SharedString>,
    load: Option<Task<()>>,
    debounce: Option<Task<()>>,
    pick: Rc<PickFn>,
    scroll: UniformListScrollHandle,
    images: Entity<ImageStore>,
    decoded: Entity<LruImageCache>,
    _subscriptions: Vec<Subscription>,
}

/// Open the dialog; `current` was picked before, if anything was. `pick` is
/// called once it's closed, unless it was canceled.
pub fn open(
    user: UserData,
    purpose: Purpose,
    current: Option<String>,
    decoded: Entity<LruImageCache>,
    window: &mut Window,
    cx: &mut App,
    pick: impl Fn(Option<String>, &mut Window, &mut App) + 'static,
) {
    let title = purpose.title();
    let picker = cx.new(|cx| {
        let query =
            crate::query_box::state("Search for a card, e.g. serra angel or a:guay", window, cx);
        let images = ImageStore::global(cx);
        let subscriptions = vec![
            cx.subscribe(&query, ArtPicker::on_query_event),
            cx.observe(&images, |_, _, cx| cx.notify()),
        ];
        let mut picker = ArtPicker {
            user,
            purpose,
            current,
            query,
            found: None,
            error: None,
            load: None,
            debounce: None,
            pick: Rc::new(pick),
            scroll: UniformListScrollHandle::new(),
            images,
            decoded,
            _subscriptions: subscriptions,
        };
        picker.search(cx);
        picker
    });
    let focus = Cell::new(true);
    let query = picker.read(cx).query.clone();
    window.open_dialog(cx, move |dialog, window, cx| {
        if focus.replace(false) {
            query.update(cx, |i, cx| i.focus(window, cx));
        }
        dialog
            .presented()
            .title(title)
            .w(px(760.))
            // Enter searches at once.
            .on_ok(|_, _, _| false)
            .child(picker.clone())
    });
}

/// The file with the art, once it's downloaded.
pub fn art_file(art: &Art, images: &Entity<ImageStore>, cx: &mut App) -> Option<Arc<Path>> {
    let key = ImageKey::new(&art.card_id, 0, ImageSize::ArtCrop);
    match images.update(cx, |store, _| store.request(&key, &art.url)) {
        ImageState::Ready(path) => Some(path),
        ImageState::Loading | ImageState::Unavailable => None,
    }
}

/// The art itself, once it's there. Fills the box it's in, which must be
/// `relative`, cutting off what doesn't fit.
pub fn art_image(
    art: &Art,
    images: &Entity<ImageStore>,
    decoded: &Entity<LruImageCache>,
    cx: &mut App,
) -> Option<Img> {
    let path = art_file(art, images, cx)?;
    Some(
        img(path)
            .image_cache(decoded)
            .absolute()
            .inset_0()
            .size_full()
            .object_fit(ObjectFit::Cover),
    )
}

/// A strip of the art, once it's there. Fills the box it's in, which must be
/// `relative` and much wider than it's tall. `focus` is where the strip is in
/// the art, 0 at the top and 1 at the bottom: what art is of is mostly above its
/// middle. `travel` is told how much taller than the strip the art is.
pub fn art_banner(
    art: &Art,
    focus: f32,
    radii: Corners<Pixels>,
    travel: Option<Rc<Cell<Pixels>>>,
    images: &Entity<ImageStore>,
    decoded: &Entity<LruImageCache>,
    cx: &mut App,
) -> Option<impl IntoElement + use<>> {
    let path = art_file(art, images, cx)?;
    let decoded = decoded.clone();
    let paint = move |bounds: Bounds<Pixels>, _, window: &mut Window, cx: &mut App| {
        let image = decoded.update(cx, |cache, cx| cache.load(&path.into(), window, cx));
        // Until it's decoded, which renders this again.
        let Some(Ok(image)) = image else { return };
        let mut whole = ObjectFit::Cover.get_bounds(bounds, image.size(0));
        let hidden = whole.size.height - bounds.size.height;
        whole.origin.y = bounds.top() - hidden * focus;
        if let Some(travel) = &travel {
            travel.set(hidden);
        }
        if let Err(e) = window.paint_image(bounds, whole, radii, image, 0, false) {
            eprintln!("can't draw a banner: {e}");
        }
    };
    Some(canvas(|_, _, _| (), paint).absolute().inset_0().size_full())
}

impl ArtPicker {
    fn on_query_event(
        &mut self,
        _: Entity<InputState>,
        event: &InputEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                self.debounce = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(DEBOUNCE).await;
                    let _ = this.update(cx, |this, cx| this.search(cx));
                }));
            }
            InputEvent::PressEnter { .. } => {
                self.debounce = None;
                self.search(cx);
            }
            InputEvent::Focus | InputEvent::Blur => {}
        }
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        let query = self.query.read(cx).value();
        let user = self.user.clone();
        let asked = query.to_string();
        let deck = self.purpose.deck().map(str::to_string);
        self.load = Some(run(
            cx,
            move || user.find_art(&asked, deck.as_deref(), LIMIT),
            move |this, found, cx| {
                match found {
                    Ok(found) => {
                        this.error = None;
                        this.found = Some((query, found));
                        this.scroll.scroll_to_item(0, ScrollStrategy::Top);
                    }
                    Err(e) => this.error = Some(e.into()),
                }
                cx.notify();
            },
        ));
    }

    fn pick(&mut self, card_id: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        window.close_dialog(cx);
        (self.pick)(card_id, window, cx);
    }

    fn render_rows(&mut self, rows: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        rows.map(|row| {
            let tiles: Vec<AnyElement> = (row * COLUMNS..(row + 1) * COLUMNS)
                .map(|i| self.render_art(i, cx))
                .collect();
            h_flex()
                .w_full()
                .h(px(ROW_HEIGHT))
                .items_start()
                .gap(px(GAP))
                .children(tiles)
                .into_any_element()
        })
        .collect()
    }

    /// The tile of what was found `i`th, or the space it would take.
    fn render_art(&mut self, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let art = (self.found.as_ref()).and_then(|(_, found)| found.get(i).cloned());
        let Some(art) = art else {
            return div().flex_1().into_any_element();
        };
        let image = art_image(&art, &self.images, &self.decoded, cx);
        let theme = cx.theme();
        let picked = self.current.as_ref() == Some(&art.card_id);
        let id = art.card_id.clone();
        v_flex()
            .id(ElementId::Name(format!("art-{}", art.card_id).into()))
            .role(Role::Button)
            .aria_label(art.name.clone())
            .group("art")
            .flex_1()
            .min_w_0()
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, window, cx| {
                this.pick(Some(id.clone()), window, cx);
            }))
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(px(ART_HEIGHT))
                    .rounded(theme.radius)
                    .bg(theme.muted)
                    .children(image.map(|image| image.rounded(theme.radius)))
                    // Drawn over the art, to stay visible on it.
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .rounded(theme.radius)
                            .border_2()
                            .border_color(if picked {
                                theme.ring
                            } else {
                                theme.transparent
                            })
                            .group_hover("art", |s| s.border_color(theme.ring)),
                    ),
            )
            .child(div().pt_1().truncate().text_xs().child(art.name))
            .child(
                div()
                    .truncate()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .children(art.artist),
            )
            .test_support()
            .into_any_element()
    }
}

impl Render for ArtPicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let room = f32::from(window.viewport_size().height) - AROUND_LIST;
        let height = px(room.clamp(ROW_HEIGHT, LIST_HEIGHT));
        let hint = match (&self.error, &self.found) {
            (Some(e), _) => Label::new(e.clone())
                .text_xs()
                .text_color(cx.theme().danger)
                .into_any_element(),
            (None, Some((query, found))) if query.trim().is_empty() => {
                if found.is_empty() {
                    muted("Search for a card to use its art.", cx)
                } else if self.purpose.deck().is_some() {
                    muted("From this deck. Search to use any other card.", cx)
                } else {
                    muted("From your cards. Search to use any other.", cx)
                }
            }
            (None, Some((_, found))) if found.is_empty() => muted("No art matches.", cx),
            (None, Some((_, found))) if found.len() >= LIMIT => {
                muted(format!("The first {LIMIT} that match."), cx)
            }
            (None, Some((_, found))) => muted(
                ui::plural(found.len() as u32, "illustration", "illustrations"),
                cx,
            ),
            (None, None) => muted("Looking through the cards…", cx),
        };
        let rows = (self.found.as_ref()).map_or(0, |(_, found)| found.len().div_ceil(COLUMNS));
        let remove = self.current.is_some().then(|| {
            Button::new("art-remove")
                .ghost()
                .label(self.purpose.remove_label())
                .on_click(cx.listener(|this, _, window, cx| this.pick(None, window, cx)))
        });
        v_flex()
            .gap_3()
            .child(crate::query_box::query_box(&self.query))
            .child(hint)
            .child(
                div()
                    .relative()
                    .h(height)
                    .child(
                        uniform_list(
                            "art",
                            rows,
                            cx.processor(|this, range, _, cx| this.render_rows(range, cx)),
                        )
                        .track_scroll(&self.scroll)
                        .size_full(),
                    )
                    .vertical_scrollbar(&self.scroll),
            )
            .child(
                DialogFooter::new().children(remove).child(
                    Button::new("art-cancel")
                        .label("Cancel")
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                ),
            )
    }
}
