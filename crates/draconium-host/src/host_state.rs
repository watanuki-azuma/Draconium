/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Pure Rust host state machines, bounded queues, and bridge command parsers.
//!
//! Deliberately free of `servo` and `winit` types so every limit check,
//! debounce timer, worker/byte budget, and command parser can be unit-tested
//! standalone with `rustc --edition 2024 --test -D warnings`.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

#[cfg(not(test))]
use crate::json;
// Also compiled as an independent crate by the standalone test harness.
#[cfg(test)]
#[allow(dead_code)]
#[path = "json.rs"]
mod json;

pub(crate) const CLOSE_POLL_INTERVAL: Duration = Duration::from_millis(25);
pub(crate) const CLOSE_TIMEOUT: Duration = Duration::from_millis(500);
/// Ignore `WindowEvent::Moved` shortly after startup or programmatic moves so
/// OS placement events do not clobber the user's saved position.
pub(crate) const PROGRAMMATIC_MOVE_GRACE: Duration = Duration::from_millis(300);
/// How long a move burst must be quiet before its final position is saved.
pub(crate) const MOVE_SAVE_QUIET: Duration = Duration::from_millis(400);

/// Hard cap on simultaneously open child windows per host process.
pub(crate) const MAX_CHILD_WINDOWS: usize = 4;
pub(crate) const MAX_PENDING_CAPTURES: usize = 4;
pub(crate) const MAX_PENDING_IPC: usize = 32;
pub(crate) const MAX_PENDING_IPC_BYTES: usize = 48 * 1024 * 1024;
pub(crate) const MAX_PENDING_PAGE_EVENTS: usize = 32;
pub(crate) const MAX_ASYNC_WORKERS: usize = 4;

pub(crate) const MIN_SET_WINDOW_SIZE: (u32, u32) = (200, 120);
pub(crate) const MAX_SET_WINDOW_SIZE: (u32, u32) = (7680, 4320);

/// Compute effective `(min, max)` logical inner size limits for `setSize`
/// and validate that the configured window bounds are consistent.
pub(crate) fn compute_effective_window_limits(
    min_size: Option<(u32, u32)>,
    max_size: Option<(u32, u32)>,
    allow_window_sizing: bool,
) -> Result<((u32, u32), (u32, u32)), String> {
    let min = min_size.map_or(MIN_SET_WINDOW_SIZE, |(w, h)| {
        (w.max(MIN_SET_WINDOW_SIZE.0), h.max(MIN_SET_WINDOW_SIZE.1))
    });
    let max = max_size.map_or(MAX_SET_WINDOW_SIZE, |(w, h)| {
        (w.min(MAX_SET_WINDOW_SIZE.0), h.min(MAX_SET_WINDOW_SIZE.1))
    });
    let inconsistent_os_limits = min_size
        .zip(max_size)
        .is_some_and(|(min_cfg, max_cfg)| min_cfg.0 > max_cfg.0 || min_cfg.1 > max_cfg.1);
    if inconsistent_os_limits || (allow_window_sizing && (min.0 > max.0 || min.1 > max.1)) {
        return Err("Window size limits do not overlap with the permitted dimensions".to_owned());
    }
    Ok((min, max))
}

/// Bounded worker concurrency tracker shared by a window and its children.
#[derive(Clone, Default)]
pub(crate) struct AsyncWorkers {
    active: Arc<AtomicUsize>,
}

impl AsyncWorkers {
    pub(crate) fn try_reserve(&self) -> Result<AsyncWorkerGuard, String> {
        let mut active = self.active.load(Ordering::Relaxed);
        while active < MAX_ASYNC_WORKERS {
            match self.active.compare_exchange_weak(
                active,
                active + 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Ok(AsyncWorkerGuard(self.clone())),
                Err(observed) => active = observed,
            }
        }
        Err("Background workers are busy; please try again after completion".to_owned())
    }

    #[cfg(test)]
    fn active_count(&self) -> usize {
        self.active.load(Ordering::Relaxed)
    }
}

pub(crate) struct AsyncWorkerGuard(AsyncWorkers);

impl Drop for AsyncWorkerGuard {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::Relaxed);
    }
}

pub(crate) fn queue_request<T>(
    queue: &RefCell<VecDeque<T>>,
    limit: usize,
    request: T,
) -> Result<(), String> {
    let mut queue = queue.borrow_mut();
    if queue.len() >= limit {
        return Err(
            "Host request queue is full; please try again after pending operations finish"
                .to_owned(),
        );
    }
    queue.push_back(request);
    Ok(())
}

/// Tracks total bytes queued in the per-WebView asynchronous IPC queue.
#[derive(Default)]
pub(crate) struct AsyncByteBudget {
    queued: Cell<usize>,
}

impl AsyncByteBudget {
    pub(crate) fn try_reserve(&self, bytes: usize) -> Result<(), String> {
        let current = self.queued.get();
        if bytes > MAX_PENDING_IPC_BYTES - current {
            return Err("Async request payload exceeds the queue byte limit".to_owned());
        }
        self.queued.set(current + bytes);
        Ok(())
    }

    pub(crate) fn release(&self, bytes: usize) {
        self.queued.set(self.queued.get().saturating_sub(bytes));
    }

    pub(crate) fn clear(&self) {
        self.queued.set(0);
    }

    #[cfg(test)]
    fn used(&self) -> usize {
        self.queued.get()
    }
}

/// Debounces OS `Moved` notifications so startup placement and rapid drags do
/// not overwrite or spam persisted window positions.
#[derive(Default)]
pub(crate) struct MoveDebounce {
    pending: Cell<Option<((i32, i32), Instant)>>,
    ignore_until: Cell<Option<Instant>>,
}

impl MoveDebounce {
    pub(crate) fn suppress_for_grace(&self, now: Instant) {
        self.ignore_until.set(Some(now + PROGRAMMATIC_MOVE_GRACE));
    }

    pub(crate) fn is_suppressed(&self, now: Instant) -> bool {
        self.ignore_until.get().is_some_and(|until| now < until)
    }

    pub(crate) fn record(&self, pos: (i32, i32), now: Instant) {
        self.pending.set(Some((pos, now)));
    }

    pub(crate) fn take_ready(&self, force: bool, now: Instant) -> Option<(i32, i32)> {
        let (pos, at) = self.pending.get()?;
        if !force && now.saturating_duration_since(at) < MOVE_SAVE_QUIET {
            return None;
        }
        self.pending.set(None);
        Some(pos)
    }

    pub(crate) fn next_due(&self) -> Option<Instant> {
        self.pending.get().map(|(_, at)| at + MOVE_SAVE_QUIET)
    }
}

pub(crate) fn close_timed_out(started: Instant, now: Instant) -> bool {
    now.saturating_duration_since(started) > CLOSE_TIMEOUT
}

pub(crate) fn close_poll_deadline(now: Instant) -> Instant {
    now + CLOSE_POLL_INTERVAL
}

pub(crate) fn parse_bridge_bool(payload: &str) -> Result<bool, String> {
    match payload.trim() {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        _ => Err(format!("invalid boolean value: {payload}")),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResizeEdge {
    North,
    South,
    East,
    West,
    NorthEast,
    NorthWest,
    SouthEast,
    SouthWest,
}

pub(crate) fn parse_resize_edge(payload: &str) -> Result<ResizeEdge, String> {
    match payload.trim().to_ascii_lowercase().as_str() {
        "n" | "north" => Ok(ResizeEdge::North),
        "s" | "south" => Ok(ResizeEdge::South),
        "e" | "east" => Ok(ResizeEdge::East),
        "w" | "west" => Ok(ResizeEdge::West),
        "ne" | "northeast" => Ok(ResizeEdge::NorthEast),
        "nw" | "northwest" => Ok(ResizeEdge::NorthWest),
        "se" | "southeast" => Ok(ResizeEdge::SouthEast),
        "sw" | "southwest" => Ok(ResizeEdge::SouthWest),
        other => Err(format!("Invalid resize direction: {other}")),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AttentionLevel {
    Critical,
    Informational,
    None,
}

pub(crate) fn parse_attention_level(payload: &str) -> Result<AttentionLevel, String> {
    match payload.trim() {
        "critical" => Ok(AttentionLevel::Critical),
        "informational" => Ok(AttentionLevel::Informational),
        "" | "none" => Ok(AttentionLevel::None),
        _ => Err(format!("invalid user attention level: {payload}")),
    }
}

pub(crate) fn parse_size_request(
    payload: &str,
    min_size: (u32, u32),
    max_size: (u32, u32),
) -> Result<(u32, u32), String> {
    let dimension = |key| {
        json::json_get_strict_u32(payload, key)
            .filter(|&value| value > 0)
            .ok_or_else(|| format!("{key} must be a positive integer"))
    };
    let width = dimension("width")?;
    let height = dimension("height")?;
    Ok((
        width.clamp(min_size.0, max_size.0),
        height.clamp(min_size.1, max_size.1),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effective_window_limits_enforce_consistency_and_bridge_overlap() {
        assert_eq!(
            compute_effective_window_limits(None, None, true),
            Ok((MIN_SET_WINDOW_SIZE, MAX_SET_WINDOW_SIZE))
        );
        assert_eq!(
            compute_effective_window_limits(Some((100, 80)), Some((9000, 5000)), true),
            Ok((MIN_SET_WINDOW_SIZE, MAX_SET_WINDOW_SIZE))
        );
        // Native-only (bridge sizing disabled) accepts small max sizes.
        assert!(compute_effective_window_limits(None, Some((180, 100)), false).is_ok());
        // Bridge sizing enabled requires overlap with MIN_SET_WINDOW_SIZE (200x120).
        assert!(compute_effective_window_limits(None, Some((180, 100)), true).is_err());
        // Inverted min > max fails regardless of bridge sizing.
        assert!(
            compute_effective_window_limits(Some((500, 400)), Some((400, 400)), false).is_err()
        );
        assert!(
            compute_effective_window_limits(Some((400, 500)), Some((400, 400)), false).is_err()
        );
    }

    #[test]
    fn worker_slots_are_bounded_and_reusable() {
        let workers = AsyncWorkers::default();
        let mut slots = (0..MAX_ASYNC_WORKERS)
            .map(|_| workers.try_reserve().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(workers.active_count(), MAX_ASYNC_WORKERS);
        assert!(workers.try_reserve().is_err());
        slots.pop();
        assert_eq!(workers.active_count(), MAX_ASYNC_WORKERS - 1);
        assert!(workers.try_reserve().is_ok());
        drop(slots);
        assert_eq!(workers.active_count(), 0);
    }

    #[test]
    fn full_request_queue_preserves_queued_requests() {
        let queue = RefCell::new(VecDeque::new());
        assert!(queue_request(&queue, 1, "first").is_ok());
        assert!(queue_request(&queue, 1, "second").is_err());
        assert_eq!(queue.into_inner().pop_front(), Some("first"));
    }

    #[test]
    fn async_byte_budget_prevents_overflow_and_tracks_releases() {
        let budget = AsyncByteBudget::default();
        assert!(budget.try_reserve(MAX_PENDING_IPC_BYTES - 16).is_ok());
        assert_eq!(budget.used(), MAX_PENDING_IPC_BYTES - 16);
        assert!(budget.try_reserve(17).is_err());
        assert_eq!(budget.used(), MAX_PENDING_IPC_BYTES - 16);
        assert!(budget.try_reserve(16).is_ok());
        assert_eq!(budget.used(), MAX_PENDING_IPC_BYTES);
        budget.release(100);
        assert_eq!(budget.used(), MAX_PENDING_IPC_BYTES - 100);
        budget.clear();
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn move_debounce_respects_grace_and_quiet_periods() {
        let debounce = MoveDebounce::default();
        let t0 = Instant::now();
        debounce.suppress_for_grace(t0);
        assert!(debounce.is_suppressed(t0));
        assert!(debounce.is_suppressed(t0 + Duration::from_millis(299)));
        assert!(!debounce.is_suppressed(t0 + PROGRAMMATIC_MOVE_GRACE));

        assert_eq!(debounce.take_ready(false, t0), None);
        assert_eq!(debounce.next_due(), None);

        debounce.record((120, 240), t0);
        assert_eq!(debounce.next_due(), Some(t0 + MOVE_SAVE_QUIET));
        assert_eq!(
            debounce.take_ready(false, t0 + Duration::from_millis(399)),
            None
        );
        assert_eq!(
            debounce.take_ready(false, t0 + MOVE_SAVE_QUIET),
            Some((120, 240))
        );
        assert_eq!(debounce.take_ready(true, t0 + MOVE_SAVE_QUIET), None);

        debounce.record((300, 400), t0);
        assert_eq!(debounce.take_ready(true, t0), Some((300, 400)));
        assert_eq!(debounce.next_due(), None);
    }

    #[test]
    fn close_timeout_and_poll_deadline_behave_as_configured() {
        let start = Instant::now();
        assert!(!close_timed_out(start, start));
        assert!(!close_timed_out(start, start + CLOSE_TIMEOUT));
        assert!(close_timed_out(
            start,
            start + CLOSE_TIMEOUT + Duration::from_millis(1)
        ));
        assert_eq!(
            close_poll_deadline(start).duration_since(start),
            CLOSE_POLL_INTERVAL
        );
    }

    #[test]
    fn parse_bridge_bool_accepts_expected_tokens() {
        assert_eq!(parse_bridge_bool("true"), Ok(true));
        assert_eq!(parse_bridge_bool(" 1\n"), Ok(true));
        assert_eq!(parse_bridge_bool("false"), Ok(false));
        assert_eq!(parse_bridge_bool(" 0 "), Ok(false));
        for invalid in ["", "yes", "TRUE", "2", "null"] {
            assert!(parse_bridge_bool(invalid).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn parse_resize_edge_supports_short_and_long_names() {
        assert_eq!(parse_resize_edge("n"), Ok(ResizeEdge::North));
        assert_eq!(parse_resize_edge(" North "), Ok(ResizeEdge::North));
        assert_eq!(parse_resize_edge("s"), Ok(ResizeEdge::South));
        assert_eq!(parse_resize_edge("south"), Ok(ResizeEdge::South));
        assert_eq!(parse_resize_edge("e"), Ok(ResizeEdge::East));
        assert_eq!(parse_resize_edge("w"), Ok(ResizeEdge::West));
        assert_eq!(parse_resize_edge("NE"), Ok(ResizeEdge::NorthEast));
        assert_eq!(parse_resize_edge("northwest"), Ok(ResizeEdge::NorthWest));
        assert_eq!(parse_resize_edge("se"), Ok(ResizeEdge::SouthEast));
        assert_eq!(parse_resize_edge("sw"), Ok(ResizeEdge::SouthWest));
        assert!(parse_resize_edge("").is_err());
        assert!(parse_resize_edge("center").is_err());
    }

    #[test]
    fn parse_attention_level_validates_known_values() {
        assert_eq!(
            parse_attention_level("critical"),
            Ok(AttentionLevel::Critical)
        );
        assert_eq!(
            parse_attention_level(" informational "),
            Ok(AttentionLevel::Informational)
        );
        assert_eq!(parse_attention_level("none"), Ok(AttentionLevel::None));
        assert_eq!(parse_attention_level("  "), Ok(AttentionLevel::None));
        assert!(parse_attention_level("high").is_err());
    }

    #[test]
    fn parse_size_request_validates_strict_integers_and_clamps() {
        let min = (200, 120);
        let max = (1920, 1080);
        assert_eq!(
            parse_size_request(r#"{"width":800,"height":600}"#, min, max),
            Ok((800, 600))
        );
        assert_eq!(
            parse_size_request(r#"{"width":50,"height":4000}"#, min, max),
            Ok((200, 1080))
        );
        for bad in [
            r#"{"width":0,"height":600}"#,
            r#"{"width":800,"height":0}"#,
            r#"{"width":0800,"height":600}"#,
            r#"{"width":800.5,"height":600}"#,
            r#"{"width":-1,"height":600}"#,
            r#"{"width":"800","height":600}"#,
            r#"{"width":800}"#,
            r#"{}"#,
        ] {
            assert!(parse_size_request(bad, min, max).is_err(), "{bad}");
        }
    }

    #[test]
    fn queue_limits_and_bounds_are_non_zero() {
        assert!(MAX_CHILD_WINDOWS > 0);
        assert!(MAX_PENDING_IPC > 0);
        assert!(MAX_PENDING_PAGE_EVENTS > 0);
        let captures = RefCell::new(VecDeque::new());
        for i in 0..MAX_PENDING_CAPTURES {
            assert!(queue_request(&captures, MAX_PENDING_CAPTURES, i).is_ok());
        }
        assert!(queue_request(&captures, MAX_PENDING_CAPTURES, 99).is_err());
    }
}
