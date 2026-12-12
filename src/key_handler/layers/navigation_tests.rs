// Tests for src/key_handler/layers/navigation.rs — extracted from the
// module plus hand-written regression tests (review M-18/M-13).

use super::navigation::NavigationLayer;
use crate::tui::app::App;
use crossterm::event::{KeyCode, KeyEventKind, KeyEventState, KeyModifiers};
use std::cell::Cell;
use std::rc::Rc;

fn make_key(code: KeyCode, modifiers: KeyModifiers) -> crossterm::event::KeyEvent {
    crossterm::event::KeyEvent {
        code,
        modifiers,
        kind: KeyEventKind::Press,
        state: KeyEventState::NONE,
    }
}

async fn make_app() -> App {
    App::new(
        crate::config::Config::default(),
        std::path::PathBuf::from("."),
    )
    .await
}

#[tokio::test]
async fn navigate_up_from_middle() {
    let selected = Rc::new(Cell::new(3usize));
    let selected_getter = {
        let s = Rc::clone(&selected);
        Box::new(move |_: &App| s.get())
    };
    let selected_setter = {
        let s = Rc::clone(&selected);
        Box::new(move |_: &mut App, idx| s.set(idx))
    };
    let item_count = Box::new(|_: &App| 5usize);

    let mut nav = NavigationLayer::new(item_count, selected_getter, selected_setter);
    let key = make_key(KeyCode::Up, KeyModifiers::NONE);
    let mut app = make_app().await;
    nav.handle(&mut app, &key).unwrap();
    assert_eq!(selected.get(), 2);
}

#[tokio::test]
async fn navigate_up_from_zero_cycles_to_end() {
    let selected = Rc::new(Cell::new(0usize));
    let selected_getter = {
        let s = Rc::clone(&selected);
        Box::new(move |_: &App| s.get())
    };
    let selected_setter = {
        let s = Rc::clone(&selected);
        Box::new(move |_: &mut App, idx| s.set(idx))
    };
    let item_count = Box::new(|_: &App| 5usize);

    let mut nav = NavigationLayer::new(item_count, selected_getter, selected_setter);
    let key = make_key(KeyCode::Up, KeyModifiers::NONE);
    let mut app = make_app().await;
    nav.handle(&mut app, &key).unwrap();
    assert_eq!(selected.get(), 4);
}

#[tokio::test]
async fn navigate_down_from_middle() {
    let selected = Rc::new(Cell::new(2usize));
    let selected_getter = {
        let s = Rc::clone(&selected);
        Box::new(move |_: &App| s.get())
    };
    let selected_setter = {
        let s = Rc::clone(&selected);
        Box::new(move |_: &mut App, idx| s.set(idx))
    };
    let item_count = Box::new(|_: &App| 5usize);

    let mut nav = NavigationLayer::new(item_count, selected_getter, selected_setter);
    let key = make_key(KeyCode::Down, KeyModifiers::NONE);
    let mut app = make_app().await;
    nav.handle(&mut app, &key).unwrap();
    assert_eq!(selected.get(), 3);
}

#[tokio::test]
async fn navigate_down_at_end_wraps_to_zero() {
    let selected = Rc::new(Cell::new(4usize));
    let selected_getter = {
        let s = Rc::clone(&selected);
        Box::new(move |_: &App| s.get())
    };
    let selected_setter = {
        let s = Rc::clone(&selected);
        Box::new(move |_: &mut App, idx| s.set(idx))
    };
    let item_count = Box::new(|_: &App| 5usize);

    let mut nav = NavigationLayer::new(item_count, selected_getter, selected_setter);
    let key = make_key(KeyCode::Down, KeyModifiers::NONE);
    let mut app = make_app().await;
    nav.handle(&mut app, &key).unwrap();
    assert_eq!(selected.get(), 0);
}

#[tokio::test]
async fn navigate_up_empty_list_noop() {
    let selected = Rc::new(Cell::new(0usize));
    let selected_getter = {
        let s = Rc::clone(&selected);
        Box::new(move |_: &App| s.get())
    };
    let selected_setter = {
        let s = Rc::clone(&selected);
        Box::new(move |_: &mut App, idx| s.set(idx))
    };
    let item_count = Box::new(|_: &App| 0usize);

    let mut nav = NavigationLayer::new(item_count, selected_getter, selected_setter);
    let key = make_key(KeyCode::Up, KeyModifiers::NONE);
    let mut app = make_app().await;
    nav.handle(&mut app, &key).unwrap();
    assert_eq!(selected.get(), 0);
}

// Review M-18 regression: Ctrl+K/Ctrl+J must not navigate (only plain
// chars fire the vim-style arms); Up/Down always navigate.
#[tokio::test]
async fn ctrl_k_does_not_navigate() {
    let selected = Rc::new(Cell::new(2usize));
    let selected_getter = {
        let s = Rc::clone(&selected);
        Box::new(move |_: &App| s.get())
    };
    let selected_setter = {
        let s = Rc::clone(&selected);
        Box::new(move |_: &mut App, idx| s.set(idx))
    };
    let item_count = Box::new(|_: &App| 5usize);

    let mut nav = NavigationLayer::new(item_count, selected_getter, selected_setter);
    let key = make_key(KeyCode::Char('k'), KeyModifiers::CONTROL);
    let mut app = make_app().await;
    nav.handle(&mut app, &key).unwrap();
    assert_eq!(selected.get(), 2);
}

#[tokio::test]
async fn plain_k_navigates_up() {
    let selected = Rc::new(Cell::new(2usize));
    let selected_getter = {
        let s = Rc::clone(&selected);
        Box::new(move |_: &App| s.get())
    };
    let selected_setter = {
        let s = Rc::clone(&selected);
        Box::new(move |_: &mut App, idx| s.set(idx))
    };
    let item_count = Box::new(|_: &App| 5usize);

    let mut nav = NavigationLayer::new(item_count, selected_getter, selected_setter);
    let key = make_key(KeyCode::Char('k'), KeyModifiers::NONE);
    let mut app = make_app().await;
    nav.handle(&mut app, &key).unwrap();
    assert_eq!(selected.get(), 1);
}

#[tokio::test]
async fn plain_j_navigates_down() {
    let selected = Rc::new(Cell::new(2usize));
    let selected_getter = {
        let s = Rc::clone(&selected);
        Box::new(move |_: &App| s.get())
    };
    let selected_setter = {
        let s = Rc::clone(&selected);
        Box::new(move |_: &mut App, idx| s.set(idx))
    };
    let item_count = Box::new(|_: &App| 5usize);

    let mut nav = NavigationLayer::new(item_count, selected_getter, selected_setter);
    let key = make_key(KeyCode::Char('j'), KeyModifiers::NONE);
    let mut app = make_app().await;
    nav.handle(&mut app, &key).unwrap();
    assert_eq!(selected.get(), 3);
}

// Review M-13/pass-13 regression: AltGr-typed chars are reported as ALT
// (crossterm folds the AltGr CTRL bit away) and must still navigate —
// only CTRL-alone combos are rejected.
#[tokio::test]
async fn altgr_k_navigates_up() {
    let selected = Rc::new(Cell::new(2usize));
    let selected_getter = {
        let s = Rc::clone(&selected);
        Box::new(move |_: &App| s.get())
    };
    let selected_setter = {
        let s = Rc::clone(&selected);
        Box::new(move |_: &mut App, idx| s.set(idx))
    };
    let item_count = Box::new(|_: &App| 5usize);

    let mut nav = NavigationLayer::new(item_count, selected_getter, selected_setter);
    let key = make_key(KeyCode::Char('k'), KeyModifiers::ALT);
    let mut app = make_app().await;
    nav.handle(&mut app, &key).unwrap();
    assert_eq!(selected.get(), 1);
}

#[tokio::test]
async fn ctrl_alt_k_does_not_navigate() {
    let selected = Rc::new(Cell::new(2usize));
    let selected_getter = {
        let s = Rc::clone(&selected);
        Box::new(move |_: &App| s.get())
    };
    let selected_setter = {
        let s = Rc::clone(&selected);
        Box::new(move |_: &mut App, idx| s.set(idx))
    };
    let item_count = Box::new(|_: &App| 5usize);

    let mut nav = NavigationLayer::new(item_count, selected_getter, selected_setter);
    let key = make_key(
        KeyCode::Char('k'),
        KeyModifiers::CONTROL | KeyModifiers::ALT,
    );
    let mut app = make_app().await;
    nav.handle(&mut app, &key).unwrap();
    assert_eq!(selected.get(), 2);
}
