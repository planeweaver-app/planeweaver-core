//! A ping: a transient mark on a map point, never part of the document.
//!
//! The original Dungeon Revealer publishes a `MapPing { id, x, y }` over its
//! pub-sub channel; every connected view draws a red ring there and then
//! forgets it. Nothing about a ping is stored, merged or exported, so this
//! crate models it as pure view state: a point and the instant it was placed,
//! with the lifetime carried alongside.
//!
//! The timing and the size are deliberately quicker and larger than the
//! original's 2000 ms, 10-to-20 ring: at a table the original's mark was easy
//! to miss at the far end of a projector. See [`PING_LIFETIME`] and
//! [`PING_END_RADIUS`].

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::token::TokenColor;
use crate::Point;
use uuid::Uuid;

/// How long a ping stays on screen.
///
/// The original animates its ring for 2000 ms (`config: { duration: 2000 }`
/// in `map-view.tsx`). The table wants a quicker mark, so it lives for
/// 900 ms: long enough to read, short enough not to linger after a click.
pub const PING_LIFETIME: Duration = Duration::from_millis(900);

/// The ring's screen radius when a ping appears, in logical pixels.
///
/// The original draws its ring at `initialRadius = 10 * factor`; this starts
/// a little larger so the growing ring is visible from its first frame.
pub const PING_START_RADIUS: f32 = 12.0;

/// The ring's screen radius when a ping expires, in logical pixels.
///
/// The original stops at `markerRadius = 20`. At a projector's distance that
/// was easy to miss, so the final ring is 38 logical pixels: nearly twice
/// the original, while still small enough to point at one square. It is a
/// screen size, not a map size, so it reads the same at any zoom.
pub const PING_END_RADIUS: f32 = 38.0;

/// The ring's stroke width is the renderer's, not a setting: the mark is a
/// thin outline at every size, so a larger ring reaches farther without
/// becoming a filled disc.

/// The narrowest and widest final radius a person can ask for, in logical
/// pixels. The narrowest is the radius the ring starts at, so every ping
/// grows; the widest points at a whole room from a projector.
pub const PING_MIN_RADIUS: f32 = PING_START_RADIUS;
pub const PING_MAX_RADIUS: f32 = 120.0;

/// A map's ping appearance, saved with the document.
///
/// The mark itself is transient and never saved; how it looks is a property
/// of the map, like its grid and measure unit, so opening the map on another
/// machine draws the same ring.
///
/// `thickness` is the ring's **final radius** in logical pixels, the size it
/// reaches as it fades. It is called thickness because that is the word the
/// settings panel uses for the mark's reach. `color` is `None` for the
/// theme's own accent; the default is the red the original renderer used.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PingStyle {
    #[serde(default = "default_ping_thickness")]
    pub thickness: f32,
    #[serde(default = "default_ping_color")]
    pub color: Option<TokenColor>,
}

/// The default final radius, for a session written before pings had a style.
fn default_ping_thickness() -> f32 {
    PING_END_RADIUS
}

/// The red the original renderer drew, kept as the default.
fn default_ping_color() -> Option<TokenColor> {
    Some(TokenColor::RED)
}

impl Default for PingStyle {
    fn default() -> Self {
        Self {
            thickness: PING_END_RADIUS,
            color: default_ping_color(),
        }
    }
}

impl PingStyle {
    /// The final radius clamped to the range the settings panel offers.
    ///
    /// A hand-edited session or an older build cannot make the ring shrink
    /// as it grows or fill the room.
    pub fn thickness(&self) -> f32 {
        if self.thickness.is_finite() {
            self.thickness.clamp(PING_MIN_RADIUS, PING_MAX_RADIUS)
        } else {
            PING_END_RADIUS
        }
    }

    /// The colour to draw, given the theme's accent.
    pub fn color_or(&self, accent: TokenColor) -> TokenColor {
        self.color.unwrap_or(accent)
    }
}

/// One transient ping on the map.
///
/// It carries its own id, as the original's `MapPing` does, so two pings at
/// the same point are two rings rather than one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ping {
    pub id: Uuid,
    pub point: Point,
    /// When the ping was placed. Monotonic, so two windows can agree on its
    /// age without either of them ticking the other.
    pub born: Instant,
}

impl Ping {
    /// The ping's age at `now`, never negative.
    pub fn age(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.born)
    }

    /// How far through its life the ping is: 0 at birth, 1 at expiry.
    pub fn progress(&self, now: Instant) -> f32 {
        (self.age(now).as_secs_f32() / PING_LIFETIME.as_secs_f32()).clamp(0.0, 1.0)
    }

    /// Whether the ping is still visible at `now`.
    pub fn is_alive(&self, now: Instant) -> bool {
        self.age(now) < PING_LIFETIME
    }

    /// The ring's radius at `now`, in logical screen pixels.
    pub fn radius(&self, now: Instant) -> f32 {
        self.radius_at(now, PING_END_RADIUS)
    }

    /// The ring's radius at `now`, reaching `end` as it expires.
    ///
    /// The map's ping style carries `end`; both windows read the same ping
    /// and the same style, so they draw the same growing ring.
    pub fn radius_at(&self, now: Instant, end: f32) -> f32 {
        let progress = self.progress(now);
        PING_START_RADIUS + (end.max(PING_MIN_RADIUS) - PING_START_RADIUS) * progress
    }

    /// The ring's opacity at `now`: fully opaque when it appears, gone when
    /// it expires, as the original's `opacity: 1 -> 0` spring.
    pub fn opacity(&self, now: Instant) -> f32 {
        1.0 - self.progress(now)
    }
}

/// The pings in flight.
///
/// A tiny board rather than an event queue: a view asks it what is alive at a
/// given instant, and expired pings simply stop being returned. Nothing here
/// serialises, which is what makes a ping impossible to save by accident.
#[derive(Debug, Clone, Default)]
pub struct Pings {
    pings: Vec<Ping>,
}

impl Pings {
    /// Place a ping and drop the ones that have already expired.
    pub fn add(&mut self, point: Point, now: Instant) -> Ping {
        self.prune(now);
        let ping = Ping {
            id: Uuid::new_v4(),
            point,
            born: now,
        };
        self.pings.push(ping);
        ping
    }

    /// Place a ping that started `age` ago.
    ///
    /// This is the capture hook's path: a proof can show a ring partway
    /// through its life without waiting for it.
    pub fn add_started(&mut self, point: Point, born: Instant, now: Instant) -> Ping {
        self.prune(now);
        let ping = Ping {
            id: Uuid::new_v4(),
            point,
            born,
        };
        if ping.is_alive(now) {
            self.pings.push(ping);
        }
        ping
    }

    /// The pings still visible at `now`, oldest first.
    pub fn active(&self, now: Instant) -> impl Iterator<Item = &Ping> {
        self.pings.iter().filter(move |ping| ping.is_alive(now))
    }

    /// How many pings are visible at `now`.
    pub fn active_count(&self, now: Instant) -> usize {
        self.active(now).count()
    }

    /// Whether nothing is visible at `now`.
    pub fn is_empty(&self, now: Instant) -> bool {
        self.active_count(now) == 0
    }

    /// Drop expired pings. `add` and `add_started` call this, so the board
    /// cannot grow without a bound while a DM keeps clicking.
    pub fn prune(&mut self, now: Instant) {
        self.pings.retain(|ping| ping.is_alive(now));
    }

    /// Remove every ping, in flight or not.
    pub fn clear(&mut self) {
        self.pings.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ping_lives_for_under_a_second_and_is_a_larger_growing_fading_ring() {
        let born = Instant::now();
        let ping = Ping {
            id: Uuid::new_v4(),
            point: Point::new(10.0, 20.0),
            born,
        };

        assert!(ping.is_alive(born));
        assert_eq!(ping.progress(born), 0.0);
        assert_eq!(ping.radius(born), PING_START_RADIUS);
        assert_eq!(ping.opacity(born), 1.0);

        let middle = born + PING_LIFETIME / 2;
        assert!(ping.is_alive(middle));
        assert!((ping.progress(middle) - 0.5).abs() < 1e-4);
        assert!((ping.radius(middle) - (PING_START_RADIUS + PING_END_RADIUS) / 2.0).abs() < 1e-4);
        assert!((ping.opacity(middle) - 0.5).abs() < 1e-4);
        assert!(
            PING_LIFETIME <= Duration::from_millis(1000),
            "the tuned ping is quicker than a second"
        );
        assert!(
            (32.0..=40.0).contains(&PING_END_RADIUS),
            "the tuned final radius reads at the table"
        );

        let expired = born + PING_LIFETIME;
        assert!(!ping.is_alive(expired));
        assert_eq!(ping.progress(expired), 1.0);
        assert_eq!(ping.opacity(expired), 0.0);
    }

    #[test]
    fn the_board_only_returns_pings_that_are_still_alive() {
        let now = Instant::now();
        let mut pings = Pings::default();
        pings.add(Point::new(1.0, 2.0), now);
        pings.add(Point::new(3.0, 4.0), now);

        assert_eq!(pings.active_count(now), 2);
        assert_eq!(pings.active(now).count(), 2);

        let later = now + PING_LIFETIME;
        assert_eq!(pings.active_count(later), 0);
        assert!(pings.is_empty(later));
    }

    #[test]
    fn placing_a_new_ping_prunes_the_expired_ones() {
        let now = Instant::now();
        let mut pings = Pings::default();
        pings.add(Point::new(1.0, 2.0), now);
        pings.add(Point::new(3.0, 4.0), now + PING_LIFETIME);

        assert_eq!(pings.pings.len(), 1, "the expired ping was dropped");
    }

    #[test]
    fn a_ping_can_be_placed_partway_through_its_life_for_a_capture() {
        let now = Instant::now();
        let mut pings = Pings::default();
        pings.add_started(Point::new(1.0, 2.0), now - Duration::from_millis(450), now);
        assert_eq!(pings.active_count(now), 1);
        let ping = pings.active(now).next().expect("the ping");
        assert!((ping.progress(now) - 0.5).abs() < 1e-4);
    }

    #[test]
    fn clearing_removes_everything() {
        let now = Instant::now();
        let mut pings = Pings::default();
        pings.add(Point::new(1.0, 2.0), now);
        pings.clear();
        assert!(pings.is_empty(now));
    }

    #[test]
    fn a_ping_style_defaults_to_the_tuned_ring_in_the_original_red() {
        let style = PingStyle::default();
        assert_eq!(style.thickness, PING_END_RADIUS);
        assert_eq!(style.thickness(), 38.0);
        assert_eq!(
            style.color,
            Some(TokenColor::RED),
            "the original renderer's red is the default"
        );
        assert_eq!(style.color_or(TokenColor::new(10, 20, 30)), TokenColor::RED);

        // The theme accent stays one of the choices, and a chosen colour is
        // kept exactly.
        let accent = PingStyle {
            color: None,
            ..PingStyle::default()
        };
        assert_eq!(
            accent.color_or(TokenColor::new(10, 20, 30)),
            TokenColor::new(10, 20, 30)
        );
        let chosen = PingStyle {
            thickness: 60.0,
            color: Some(TokenColor::new(200, 30, 40)),
        };
        assert_eq!(chosen.thickness(), 60.0);
        assert_eq!(
            chosen.color_or(TokenColor::WHITE),
            TokenColor::new(200, 30, 40)
        );
    }

    #[test]
    fn an_out_of_range_ping_thickness_is_clamped() {
        let thin = PingStyle {
            thickness: -4.0,
            ..PingStyle::default()
        };
        assert_eq!(thin.thickness(), PING_MIN_RADIUS);
        let wide = PingStyle {
            thickness: 900.0,
            ..PingStyle::default()
        };
        assert_eq!(wide.thickness(), PING_MAX_RADIUS);
        let broken = PingStyle {
            thickness: f32::NAN,
            ..PingStyle::default()
        };
        assert_eq!(broken.thickness(), PING_END_RADIUS);
    }

    #[test]
    fn the_ring_reaches_the_maps_chosen_size() {
        let born = Instant::now();
        let ping = Ping {
            id: Uuid::new_v4(),
            point: Point::new(0.0, 0.0),
            born,
        };
        assert_eq!(ping.radius_at(born, 80.0), PING_START_RADIUS);
        assert!((ping.radius_at(born + PING_LIFETIME, 80.0) - 80.0).abs() < 1e-4);
        assert!(
            (ping.radius_at(born + PING_LIFETIME / 2, 80.0) - (PING_START_RADIUS + 80.0) / 2.0)
                .abs()
                < 1e-4
        );
    }
}
