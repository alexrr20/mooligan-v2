//! The tokens a deck's cards make, and the emblems and markers they use.

use std::rc::Rc;

use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, v_flex};
use gpui_kit::{
    AnyElement, Context, ElementId, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
    div, px,
};
use scrollrack_core::decks::tokens::Token;

use super::cards::PADDING;
use super::{DeckEditor, SIDEBAR_WIDTH};
use scrollrack_core::model::Finish;

use crate::card_detail::Listed;
use crate::card_grid::{self, TILE_GAP, tiles};
use crate::user_data::DeckPage;

/// The tokens in the order they're shown in: the emblems and markers go last.
pub(super) fn shown(page: &DeckPage) -> impl Iterator<Item = &Token> {
    let tokens = page.tokens.as_deref().unwrap_or_default();
    let of = move |marker: bool| tokens.iter().filter(move |t| t.marker == marker);
    of(false).chain(of(true))
}

impl DeckEditor {
    pub(super) fn render_tokens(&self, page: &Rc<DeckPage>, cx: &mut Context<Self>) -> AnyElement {
        let Some(all) = &page.tokens else {
            return super::empty(
                "No tokens in the catalog yet",
                "It's from before Scroll Rack kept them. Update the card data in Settings to get them.",
                cx,
            )
            .into_any_element();
        };
        if all.is_empty() {
            return super::empty(
                "No tokens needed",
                "None of the cards in this deck make tokens.",
                cx,
            )
            .into_any_element();
        }
        let (columns, width) = tiles(f32::from(self.width) - SIDEBAR_WIDTH - 2. * PADDING, cx);
        let (markers, tokens): (Vec<&Token>, Vec<&Token>) = shown(page).partition(|t| t.marker);
        let sections = [("Tokens", tokens), ("Emblems and markers", markers)]
            .into_iter()
            .filter(|(_, tokens)| !tokens.is_empty())
            .map(|(title, tokens)| {
                let count = tokens.len();
                let tiles: Vec<AnyElement> = (tokens.into_iter())
                    .map(|token| self.render_token(token, width, cx))
                    .collect();
                v_flex()
                    .gap_2()
                    .child(
                        Label::new(format!("{title} · {count}"))
                            .id(title)
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().muted_foreground),
                    )
                    .child(
                        div()
                            .grid()
                            .grid_cols(columns as u16)
                            .items_start()
                            .gap_x(px(TILE_GAP))
                            .gap_y_4()
                            .children(tiles),
                    )
            })
            .collect::<Vec<_>>();
        div()
            .id("deck-tokens")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .child(v_flex().p(px(PADDING)).gap_6().children(sections))
            .test_support()
            .into_any_element()
    }

    fn render_token(&self, token: &Token, width: Pixels, cx: &mut Context<Self>) -> AnyElement {
        let (images, decoded) = (&self.images, &self.decoded);
        let picture = card_grid::picture(&token.card, Finish::Nonfoil, width, images, decoded, cx);
        let selected = self.selected.as_deref() == Some(token.card.id.as_str());
        let theme = cx.theme();
        let ring = theme.ring;
        let id = token.card.id.clone();
        let picture = match selected {
            true => picture.border_color(ring),
            false => picture,
        };
        v_flex()
            .id(ElementId::Name(format!("token-{id}").into()))
            .w(width)
            .flex_none()
            .gap(px(2.))
            .cursor_pointer()
            .on_click(
                cx.listener(move |this, _, _, cx| this.open_card(Listed::new(id.clone()), cx)),
            )
            .child(picture)
            .child(
                div()
                    .pt_1()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .truncate()
                    .child(token.card.name.clone()),
            )
            .child(
                Label::new(format!("For {}", token.sources.join(", ")))
                    .text_xs()
                    .text_color(theme.muted_foreground),
            )
            .child(
                Label::new(match token.owned {
                    0 => "None in your collection".to_string(),
                    n => format!("You own {n}"),
                })
                .text_xs()
                .text_color(match token.owned {
                    0 => theme.muted_foreground,
                    _ => theme.success,
                }),
            )
            .test_support()
            .into_any_element()
    }
}
