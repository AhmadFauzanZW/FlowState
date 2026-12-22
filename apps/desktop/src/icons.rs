use gpui::{px, Hsla, Styled};
use gpui_component::Icon;

/// Exact FlowState brand mark SVG (matches `apps/web/src/components/FlowStateMark.tsx`).
const FLOWSTATE_MARK_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="260 330 770 595" fill="currentColor"><path d="M 335 698 C 363 620 394 573 467 571 L 514 570 C 582 570 598 533 620 465 C 641 404 679 370 747 370 H 990 L 950 439 C 929 474 908 485 881 485 H 718 C 639 485 604 521 582 589 C 560 659 536 695 468 696 Z M 300 885 C 340 809 364 774 428 772 L 486 770 C 551 769 575 744 598 676 C 621 608 646 570 720 570 L 920 569 L 884 635 C 862 675 836 697 800 697 H 669 C 601 697 575 730 554 802 C 534 859 500 884 451 884 Z"/></svg>"#;

const CHANGES_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M6 3h8l4 4v14H6a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2Z"/><path d="M14 3v5h4M9 12h6M12 9v6M9 18h6"/></svg>"#;

const HISTORY_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="9"/><path d="M12 7v5l3 2"/></svg>"#;

const PR_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><circle cx="6" cy="5" r="2.2"/><circle cx="6" cy="19" r="2.2"/><circle cx="18" cy="19" r="2.2"/><path d="M6 7.2v9.6M13 5h3a2 2 0 0 1 2 2v9.8M15 2.5 12.5 5 15 7.5"/></svg>"#;

const BOOK_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M4 5a2 2 0 0 1 2-2h13v15H6a2 2 0 0 0-2 2V5Z"/><path d="M4 20a2 2 0 0 0 2 2h13v-4M9 7h6M9 11h4"/></svg>"#;

const BRANCH_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><circle cx="6" cy="5" r="2"/><circle cx="6" cy="19" r="2"/><circle cx="18" cy="5" r="2"/><path d="M6 7v10M18 7a8 8 0 0 1-8 8H6"/></svg>"#;

const FOLDER_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M3 7a2 2 0 0 1 2-2h5l2 2h7a2 2 0 0 1 2 2v10H3V7Z"/></svg>"#;

const KEY_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><circle cx="8" cy="9" r="5"/><path d="m12 13 7 7 3-3-2-2-2 2M5 8h.01"/></svg>"#;

const SHIELD_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="m12 3 8 3v6c0 4-5 7-8 9-3-2-8-5-8-9V6l8-3Z"/><path d="m8 12 3 3 5-6"/></svg>"#;

const TERMINAL_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4" width="18" height="16" rx="3"/><path d="m7 9 3 3-3 3M13 15h4"/></svg>"#;

const CHECK_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round"><path d="m5 12 5 5L20 7"/></svg>"#;

const CLOUD_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M17.5 19H7a4.5 4.5 0 0 1-.8-8.9A6 6 0 0 1 17.8 9a4 4 0 0 1-.3 10Z"/></svg>"#;

const ARROW_RIGHT_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="m12 5 7 7-7 7M5 12h14"/></svg>"#;

const COPY_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="9" y="9" width="11" height="11" rx="2"/><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"/></svg>"#;

const WARNING_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3 2 20h20L12 3Z"/><path d="M12 9v5M12 17h.01"/></svg>"#;

const SEARCH_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><circle cx="10.5" cy="10.5" r="6.5"/><path d="m16 16 4 4"/></svg>"#;

const REFRESH_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M21 12a9 9 0 1 1-2.6-6.3L21 8"/><path d="M21 3v5h-5"/></svg>"#;

const TREE_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M6 4v14h6M6 10h6"/><rect x="12" y="8" width="8" height="4" rx="1"/><rect x="12" y="16" width="8" height="4" rx="1"/></svg>"#;

const LIST_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M9 5h12M9 12h12M9 19h12M3 5h1M3 12h1M3 19h1"/></svg>"#;

fn build(bytes: &[u8], size: f32, color: impl Into<Hsla>) -> Icon {
    Icon::default().data(bytes).w(px(size)).h(px(size)).text_color(color.into())
}

pub fn brand_mark(size: f32, color: impl Into<Hsla>) -> Icon {
    build(FLOWSTATE_MARK_SVG, size, color)
}
pub fn changes(size: f32, color: impl Into<Hsla>) -> Icon {
    build(CHANGES_SVG, size, color)
}
pub fn history(size: f32, color: impl Into<Hsla>) -> Icon {
    build(HISTORY_SVG, size, color)
}
pub fn pr(size: f32, color: impl Into<Hsla>) -> Icon {
    build(PR_SVG, size, color)
}
pub fn book(size: f32, color: impl Into<Hsla>) -> Icon {
    build(BOOK_SVG, size, color)
}
pub fn branch(size: f32, color: impl Into<Hsla>) -> Icon {
    build(BRANCH_SVG, size, color)
}
pub fn folder(size: f32, color: impl Into<Hsla>) -> Icon {
    build(FOLDER_SVG, size, color)
}
pub fn key(size: f32, color: impl Into<Hsla>) -> Icon {
    build(KEY_SVG, size, color)
}
pub fn shield(size: f32, color: impl Into<Hsla>) -> Icon {
    build(SHIELD_SVG, size, color)
}
pub fn terminal(size: f32, color: impl Into<Hsla>) -> Icon {
    build(TERMINAL_SVG, size, color)
}
pub fn check(size: f32, color: impl Into<Hsla>) -> Icon {
    build(CHECK_SVG, size, color)
}
pub fn cloud(size: f32, color: impl Into<Hsla>) -> Icon {
    build(CLOUD_SVG, size, color)
}
pub fn arrow_right(size: f32, color: impl Into<Hsla>) -> Icon {
    build(ARROW_RIGHT_SVG, size, color)
}
pub fn copy(size: f32, color: impl Into<Hsla>) -> Icon {
    build(COPY_SVG, size, color)
}
pub fn warning(size: f32, color: impl Into<Hsla>) -> Icon {
    build(WARNING_SVG, size, color)
}
pub fn search(size: f32, color: impl Into<Hsla>) -> Icon {
    build(SEARCH_SVG, size, color)
}
pub fn refresh(size: f32, color: impl Into<Hsla>) -> Icon {
    build(REFRESH_SVG, size, color)
}
pub fn tree(size: f32, color: impl Into<Hsla>) -> Icon {
    build(TREE_SVG, size, color)
}
pub fn list(size: f32, color: impl Into<Hsla>) -> Icon {
    build(LIST_SVG, size, color)
}
