//! The Coin Rush client component: a small panel with the latest news from the server and
//! the scores, which the player can hide.
//!
//! The server sends plain text. Lines starting with `Scores:` replace the score line, and
//! `You picked up a coin.` plays a short sound. Anything else (the welcome, round start and
//! round end) replaces the news line.

use std::cell::RefCell;

use openblrq::client::exports::openblrq::engine::client_events::Guest;
use openblrq::client::openblrq::engine::audio;
use openblrq::client::openblrq::engine::input::ActionEvent;
use openblrq::client::openblrq::engine::types::Color;
use openblrq::client::openblrq::engine::ui::{self, Align, Direction, Kind, Node, Style};

const PANEL: u32 = 1;
const TITLE: u32 = 2;
const NEWS: u32 = 3;
const SCORES: u32 = 4;
const TOGGLE: u32 = 5;

const PICKUP: &str = "You picked up a coin.";
const PICKUP_SOUND: &str = "assets/sounds/coin.ogg";

struct Hud {
    news: String,
    scores: String,
    show_scores: bool,
}

thread_local! {
    static HUD: RefCell<Hud> = RefCell::new(Hud {
        news: "Waiting for the next round.".into(),
        scores: String::new(),
        show_scores: true,
    });
}

fn style(text_size: f32) -> Style {
    Style {
        width: None,
        height: None,
        direction: Direction::Column,
        align: Align::Start,
        gap: 6.0,
        padding: 0.0,
        background: None,
        text_color: Some(Color {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 1.0,
        }),
        text_size,
    }
}

fn draw(hud: &Hud) {
    let mut panel = style(16.0);
    panel.padding = 12.0;
    panel.background = Some(Color {
        r: 0.02,
        g: 0.03,
        b: 0.05,
        a: 0.7,
    });

    let mut gold = style(22.0);
    gold.text_color = Some(Color {
        r: 1.0,
        g: 0.8,
        b: 0.2,
        a: 1.0,
    });

    let mut button = style(14.0);
    button.padding = 6.0;
    button.background = Some(Color {
        r: 0.2,
        g: 0.22,
        b: 0.3,
        a: 1.0,
    });

    let mut nodes = vec![
        Node {
            id: PANEL,
            parent: None,
            kind: Kind::Panel,
            style: panel,
        },
        Node {
            id: TITLE,
            parent: Some(PANEL),
            kind: Kind::Label("Coin Rush".into()),
            style: gold,
        },
        Node {
            id: NEWS,
            parent: Some(PANEL),
            kind: Kind::Label(hud.news.clone()),
            style: style(16.0),
        },
    ];
    if hud.show_scores && !hud.scores.is_empty() {
        nodes.push(Node {
            id: SCORES,
            parent: Some(PANEL),
            kind: Kind::Label(hud.scores.clone()),
            style: style(16.0),
        });
    }
    let label = if hud.show_scores {
        "Hide scores"
    } else {
        "Show scores"
    };
    nodes.push(Node {
        id: TOGGLE,
        parent: Some(PANEL),
        kind: Kind::Button(label.into()),
        style: button,
    });
    // The tree is small and fixed, so this can only fail if the limits change.
    let _ = ui::set_tree(&nodes);
}

struct CoinRushHud;

impl Guest for CoinRushHud {
    fn init() {
        HUD.with_borrow(draw);
    }

    fn frame(_dt: f32) {}

    fn server_message(payload: Vec<u8>) {
        let text = String::from_utf8_lossy(&payload).into_owned();
        if text == PICKUP {
            let _ = audio::play(PICKUP_SOUND, 0.8, None);
            return;
        }
        HUD.with_borrow_mut(|hud| {
            if text.starts_with("Scores:") {
                hud.scores = text;
            } else {
                hud.news = text;
            }
            draw(hud);
        });
    }

    fn action(_event: ActionEvent) {}

    fn ui_pressed(id: u32) {
        if id == TOGGLE {
            HUD.with_borrow_mut(|hud| {
                hud.show_scores = !hud.show_scores;
                draw(hud);
            });
        }
    }

    fn paused(_is_paused: bool) {}
}

openblrq::export_client!(CoinRushHud);
