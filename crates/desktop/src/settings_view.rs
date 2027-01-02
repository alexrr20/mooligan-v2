//! The settings page, opened with the title bar's gear or cmd-,. Everything
//! on it takes effect at once; see [`Preferences`] for what there is.

use gpui_kit::base::ReduceMotionPreference;
use gpui_kit::component::button::Button;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, h_flex, label::Label, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, ElementId, Entity, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, TestSupportExt as _, Window, div, px,
};
use scrollrack_core::catalog::Info;
use scrollrack_core::model::{Currency, Marketplace};
use scrollrack_core::refresh::Part;

use crate::app::Tab;
use crate::card_data::CardData;
use crate::catalog::Catalog;
use crate::image_cache::ImageStore;
use crate::preferences::{Accent, Appearance, CardSize, MOTIONS, Preferences};
use crate::ui;
use crate::updates::{self, Updates};
use crate::user_data::{Revision, UserData, run, run_in};

const MAX_WIDTH: f32 = 720.;
/// Size of the accent colors.
const SWATCH: f32 = 22.;

pub struct SettingsView {
    user: UserData,
    catalog: Catalog,
    images: Entity<ImageStore>,
    /// How old the card data is. `None` until loaded.
    info: Option<Info>,
    /// What the card images take on the disk, in bytes. `None` until known.
    image_bytes: Option<u64>,
    clearing: bool,
    load: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl SettingsView {
    /// Loads nothing until it's shown, see [`Self::show`].
    pub fn new(user: UserData, catalog: Catalog, cx: &mut Context<Self>) -> Self {
        let mut subscriptions = vec![Revision::on_catalog(cx, |this: &mut Self, cx| {
            if this.load.is_some() {
                this.show(cx);
            }
        })];
        if let Some(data) = CardData::global(cx) {
            subscriptions.push(cx.observe(&data, |_, _, cx| cx.notify()));
        }
        if let Some(updates) = Updates::global(cx) {
            subscriptions.push(cx.observe(&updates, |_, _, cx| cx.notify()));
        }
        Self {
            user,
            catalog,
            images: ImageStore::global(cx),
            info: None,
            image_bytes: None,
            clearing: false,
            load: None,
            _subscriptions: subscriptions,
        }
    }

    /// Call when the page is shown.
    pub fn show(&mut self, cx: &mut Context<Self>) {
        let catalog = self.catalog.clone();
        let size = self.images.read(cx).size();
        self.load = Some(run(
            cx,
            move || (catalog.info(), size()),
            |this, (info, bytes), cx| {
                this.info = info
                    .inspect_err(|e| eprintln!("settings: can't read about the catalog: {e}"))
                    .ok();
                this.image_bytes = Some(bytes);
                cx.notify();
            },
        ));
    }

    fn change(
        &mut self,
        change: impl FnOnce(&mut Preferences),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let before = Preferences::current(cx);
        let mut now = before;
        change(&mut now);
        if now == before {
            return;
        }
        now.apply(window, cx);
        now.queue(&before, &self.user);
        let user = self.user.clone();
        // Not stopped by leaving the page.
        run_in(
            window,
            cx,
            move || user.save_settings(),
            |_, result, window, cx| {
                if let Err(e) = result {
                    ui::notify_error(format!("Couldn't save your settings: {e}"), window, cx);
                }
            },
        )
        .detach();
        cx.notify();
    }

    fn clear_images(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.clearing {
            return;
        }
        self.clearing = true;
        let clear = self.images.update(cx, |images, cx| images.clear(cx));
        let size = self.images.read(cx).size();
        run_in(
            window,
            cx,
            move || (clear(), size()),
            |this, (result, bytes), window, cx| {
                this.clearing = false;
                this.image_bytes = Some(bytes);
                if let Err(e) = result {
                    ui::notify_error(format!("Couldn't clear the images: {e}"), window, cx);
                }
                cx.notify();
            },
        )
        .detach();
        cx.notify();
    }

    /// A segmented control with these choices.
    fn choices<T: Copy + PartialEq + 'static, const N: usize>(
        &self,
        id: &'static str,
        all: [T; N],
        label: fn(T) -> &'static str,
        current: T,
        pick: fn(&mut Preferences, T),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let this = cx.entity().downgrade();
        ui::segmented(
            id,
            &all.map(label),
            all.iter().position(|t| *t == current).unwrap_or(0),
            move |i, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.change(|p| pick(p, all[i]), window, cx);
                });
            },
            cx,
        )
    }

    fn render_accents(&self, current: Accent, cx: &mut Context<Self>) -> AnyElement {
        let (own, own_ink) = {
            // The neutral one, whichever is picked.
            let theme = cx.theme();
            (theme.foreground, theme.background)
        };
        h_flex()
            .gap(px(2.))
            .children(Accent::ALL.map(|accent| {
                let on = accent == current;
                let (fill, ink) = accent
                    .colors()
                    .map_or((own, own_ink), |c| (Hsla::from(c.fill), Hsla::from(c.ink)));
                let name = accent.label();
                div()
                    .id(ElementId::Name(format!("accent-{}", accent.key()).into()))
                    .role(Role::Button)
                    .aria_label(name)
                    .aria_selected(on)
                    .p(px(2.))
                    .rounded_full()
                    .border_2()
                    .border_color(own.opacity(if on { 1. } else { 0. }))
                    .when(!on, |s| s.hover(|s| s.border_color(own.opacity(0.25))))
                    .cursor_pointer()
                    .tooltip(move |window, cx| Tooltip::new(name).build(window, cx))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.change(|p| p.accent = accent, window, cx);
                    }))
                    .child(
                        div()
                            .size(px(SWATCH))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .bg(fill)
                            .when(on, |s| {
                                s.child(Icon::new(IconName::Check).size_3().text_color(ink))
                            }),
                    )
                    .test_support()
            }))
            .into_any_element()
    }

    fn render_start(&self, current: Tab, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        ui::dropdown("settings-start")
            .outline()
            .label(current.label())
            .dropdown_menu(move |mut menu, _, _| {
                for tab in Tab::SWITCHER {
                    let this = this.clone();
                    menu = menu.item(
                        PopupMenuItem::new(tab.label())
                            .checked(tab == current)
                            .on_click(move |_, window, cx| {
                                let _ = this.update(cx, |this, cx| {
                                    this.change(|p| p.start = tab, window, cx);
                                });
                            }),
                    );
                }
                menu
            })
            .into_any_element()
    }

    fn render_format(&self, current: Option<&'static str>, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity().downgrade();
        ui::dropdown("settings-format")
            .outline()
            .label(ui::format_name(current))
            .dropdown_menu(move |menu, _, _| {
                let this = this.clone();
                ui::format_menu(menu, current, "No format", move |key, window, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.change(|p| p.format = key, window, cx);
                    });
                })
            })
            .into_any_element()
    }

    fn render_images(&self, cx: &mut Context<Self>) -> AnyElement {
        let clear = Button::new("settings-clear-images")
            .outline()
            .xsmall()
            .h(ui::CONTROL_HEIGHT)
            .px(px(10.))
            .label(if self.clearing {
                "Clearing…"
            } else {
                "Clear"
            })
            .disabled(self.clearing || self.image_bytes.is_none_or(|bytes| bytes == 0))
            .on_click(cx.listener(|this, _, window, cx| this.clear_images(window, cx)));
        h_flex()
            .gap_3()
            .children(self.image_bytes.map(|bytes| {
                Label::new(ui::bytes(bytes))
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
            }))
            .child(clear)
            .into_any_element()
    }

    /// What the marketplace is for, and what's missing for it to be of use.
    fn marketplace_text(&self, market: Marketplace) -> String {
        let currency = match market.currency() {
            Currency::Usd => "US dollars",
            Currency::Eur => "euros",
            Currency::Tix => "event tickets",
        };
        let mut text = format!("Prices and totals are {}'s, in {currency}.", market.name());
        if market == Marketplace::Cardmarket && self.info.as_ref().is_some_and(|i| !i.eur_foils) {
            text.push_str(" Foil prices need fresh card data: update it below.");
        }
        text
    }

    fn card_data_text(&self) -> String {
        match self.info.as_ref().map(|info| info.imported_day) {
            Some(Some(day)) => format!(
                "Cards, sets and current prices, imported {}.",
                ui::date(day)
            ),
            Some(None) => "Cards, sets and current prices.".to_string(),
            None => String::new(),
        }
    }

    fn price_history_text(&self) -> String {
        match self.info.as_ref().map(|info| info.prices_day) {
            Some(Some(day)) => format!(
                "Up to {}. Updating it gets the current prices too.",
                ui::date(day)
            ),
            Some(None) => "None yet. Updating it gets the current prices too.".to_string(),
            None => String::new(),
        }
    }

    /// The row about a part of the card data, with the button to update it where
    /// that can be.
    fn render_card_data(&self, part: Part, cx: &mut Context<Self>) -> AnyElement {
        let (title, mut text, id, label) = match part {
            Part::Cards => (
                "Card data",
                self.card_data_text(),
                "settings-update-cards",
                "Update cards",
            ),
            Part::Prices => (
                "Price history",
                self.price_history_text(),
                "settings-update-prices",
                "Update prices",
            ),
        };
        let Some(data) = CardData::global(cx) else {
            return row(title, text, None, cx);
        };
        let now = data.read(cx);
        if let Some(note) = now.note(part) {
            text = format!("{text} {note}");
        }
        let busy = now.stage().is_some();
        let progress = now.progress(part);
        let button = Button::new(id)
            .outline()
            .xsmall()
            .h(ui::CONTROL_HEIGHT)
            .px(px(10.))
            .label(progress.unwrap_or(label))
            .disabled(busy)
            .on_click(move |_, _, cx| data.update(cx, |data, cx| data.update_now(part, cx)));
        row(title, text, Some(button.into_any_element()), cx)
    }

    /// The version, and what there is to say and do about newer ones.
    fn render_updates(&self, now: &Preferences, cx: &mut Context<Self>) -> AnyElement {
        let version = concat!("Scroll Rack ", env!("CARGO_PKG_VERSION"));
        let Some(updates) = Updates::global(cx) else {
            let text = "This copy doesn't update itself.";
            return group("Updates", vec![row(version, text, None, cx)], cx);
        };
        let status = updates.read(cx).status();
        let check = updates::button("settings-update-app", cx).map(|b| b.into_any_element());
        let automatic = Switch::new("settings-app-updates")
            .checked(now.app_updates)
            .accessibility_label("Update Scroll Rack automatically")
            .on_change(cx.listener(|this, on: &bool, window, cx| {
                this.change(|p| p.app_updates = *on, window, cx);
            }))
            .into_any_element();
        group(
            "Updates",
            vec![
                row(
                    version,
                    status.unwrap_or("Not checked for a newer version yet.".into()),
                    check,
                    cx,
                ),
                row(
                    "Update Scroll Rack automatically",
                    "Asks GitHub for a new version every day and downloads it. It's never \
                     installed while you use the app. Off, GitHub is only contacted when you \
                     check yourself.",
                    Some(automatic),
                    cx,
                ),
            ],
            cx,
        )
    }
}

/// A heading with its settings in a box below.
fn group(title: &'static str, rows: Vec<AnyElement>, cx: &Context<SettingsView>) -> AnyElement {
    let theme = cx.theme();
    let border = theme.border;
    v_flex()
        .gap_2()
        .child(ui::section_title(title, cx))
        .child(
            v_flex()
                .rounded(theme.radius_lg)
                .border_1()
                .border_color(border)
                .children(rows.into_iter().enumerate().map(|(i, row)| {
                    div()
                        .when(i > 0, |s| s.border_t_1().border_color(border))
                        .child(row)
                })),
        )
        .into_any_element()
}

/// A setting: what it is on the left, its `control` on the right.
fn row(
    title: &'static str,
    text: impl Into<SharedString>,
    control: Option<AnyElement>,
    cx: &Context<SettingsView>,
) -> AnyElement {
    h_flex()
        .id(title)
        .px_4()
        .py_3()
        .gap_6()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(Label::new(title).text_sm().font_weight(FontWeight::MEDIUM))
                .child(
                    Label::new(text)
                        .text_xs()
                        .text_color(cx.theme().muted_foreground),
                ),
        )
        .children(control.map(|control| div().flex_none().child(control)))
        .into_any_element()
}

impl Render for SettingsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = Preferences::current(cx);
        let appearance = self.choices(
            "settings-appearance",
            Appearance::ALL,
            Appearance::label,
            now.appearance,
            |p, appearance| p.appearance = appearance,
            cx,
        );
        let card_size = self.choices(
            "settings-card-size",
            CardSize::ALL,
            CardSize::label,
            now.card_size,
            |p, size| p.card_size = size,
            cx,
        );
        let motion = self.choices(
            "settings-motion",
            MOTIONS,
            |motion| match motion {
                ReduceMotionPreference::System => "System",
                ReduceMotionPreference::Reduce => "Reduced",
                ReduceMotionPreference::Allow => "Full",
            },
            now.motion,
            |p, motion| p.motion = motion,
            cx,
        );
        let marketplace = self.choices(
            "settings-marketplace",
            Marketplace::ALL,
            Marketplace::name,
            now.marketplace,
            |p, marketplace| p.marketplace = marketplace,
            cx,
        );
        let news = Switch::new("settings-news")
            .checked(now.news)
            .accessibility_label("Magic news on Home")
            .on_change(cx.listener(|this, on: &bool, window, cx| {
                this.change(|p| p.news = *on, window, cx);
            }))
            .into_any_element();
        let updates = Switch::new("settings-card-updates")
            .checked(now.card_updates)
            .accessibility_label("Update card data automatically")
            .on_change(cx.listener(|this, on: &bool, window, cx| {
                this.change(|p| p.card_updates = *on, window, cx);
            }))
            .into_any_element();
        let groups = [
            group(
                "Appearance",
                vec![
                    row(
                        "Theme",
                        "Light, dark, or whichever your system uses.",
                        Some(appearance),
                        cx,
                    ),
                    row(
                        "Accent color",
                        "For the selected tab, buttons, checkboxes, outlines and charts.",
                        Some(self.render_accents(now.accent, cx)),
                        cx,
                    ),
                    row(
                        "Card size",
                        "In grids: search results, sets, collections and decks.",
                        Some(card_size),
                        cx,
                    ),
                    row(
                        "Motion",
                        "Reduced leaves out what slides and moves.",
                        Some(motion),
                        cx,
                    ),
                ],
                cx,
            ),
            group(
                "Prices",
                vec![row(
                    "Marketplace",
                    self.marketplace_text(now.marketplace),
                    Some(marketplace),
                    cx,
                )],
                cx,
            ),
            group(
                "General",
                vec![
                    row(
                        "Open on",
                        "The tab you see when Scroll Rack starts.",
                        Some(self.render_start(now.start, cx)),
                        cx,
                    ),
                    row(
                        "Magic news on Home",
                        "Headlines come straight from the news sites. Off, they aren't contacted.",
                        Some(news),
                        cx,
                    ),
                    row(
                        "Format for new decks",
                        "What decks you create or import start with.",
                        Some(self.render_format(now.format, cx)),
                        cx,
                    ),
                ],
                cx,
            ),
            group(
                "Data",
                vec![
                    row(
                        "Card images",
                        "Kept on this device. Cleared ones are downloaded again when needed.",
                        Some(self.render_images(cx)),
                        cx,
                    ),
                    self.render_card_data(Part::Cards, cx),
                    self.render_card_data(Part::Prices, cx),
                    row(
                        "Update card data automatically",
                        "New cards and prices every day and the price history every week, \
                         about 60 MB each.",
                        Some(updates),
                        cx,
                    ),
                ],
                cx,
            ),
            self.render_updates(&now, cx),
        ];
        div().id("settings").size_full().overflow_y_scroll().child(
            v_flex()
                .w_full()
                .max_w(px(MAX_WIDTH))
                .mx_auto()
                .px_5()
                .pt_6()
                .pb_8()
                .gap_6()
                .child(
                    div()
                        .text_2xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Settings"),
                )
                .children(groups)
                .child(ui::muted(
                    "These settings are for this device and aren't synced.",
                    cx,
                )),
        )
    }
}
