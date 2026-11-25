//! `pm->debugLevel` (`g_debugMove`) tracing: the same per-slice messages `bg_pmove.c` /
//! `bg_slidemove.c` print with `Com_Printf`, collected in a thread-local buffer so a client can
//! diff its prediction against an `etlded` started with `+set g_debugMove 2`.
//!
//! Disabled (level `0`) by default; the formatting closures are never evaluated then.

use std::cell::{Cell, RefCell};

thread_local! {
    static LEVEL: Cell<i32> = const { Cell::new(0) };
    static LOG: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// Set the debug level for this thread (`0` off, `1` events, `2` also per-bump positions).
pub fn set_level(level: i32) {
    LEVEL.with(|l| l.set(level));
}

/// Current debug level of this thread.
#[must_use]
pub fn level() -> i32 {
    LEVEL.with(Cell::get)
}

/// Drop everything collected so far.
pub fn clear() {
    LOG.with(|l| l.borrow_mut().clear());
}

/// Take the collected lines.
#[must_use]
pub fn take() -> Vec<String> {
    LOG.with(|l| std::mem::take(&mut *l.borrow_mut()))
}

/// Record `msg()` when the level is at least `min_level` (`if (pm->debugLevel > min - 1)`).
#[inline]
pub(crate) fn print(min_level: i32, msg: impl FnOnce() -> String) {
    if level() >= min_level {
        let line = msg();
        LOG.with(|l| l.borrow_mut().push(line));
    }
}

thread_local! {
    static TOUCH_ON: Cell<bool> = const { Cell::new(false) };
    static TOUCHED: RefCell<Vec<i32>> = const { RefCell::new(Vec::new()) };
}

/// Start collecting the entity numbers hit by movement traces on this thread
/// (`PM_AddTouchEnt`: slide-move impacts, the step-down trace and the ground trace). Used by
/// diagnostics / test oracles to tell world contacts from entity (mover) contacts.
pub fn record_touches(on: bool) {
    TOUCH_ON.with(|t| t.set(on));
    TOUCHED.with(|t| t.borrow_mut().clear());
}

/// Take the entity numbers collected since the last call.
#[must_use]
pub fn take_touches() -> Vec<i32> {
    TOUCHED.with(|t| std::mem::take(&mut *t.borrow_mut()))
}

/// `PM_AddTouchEnt` analogue for [`record_touches`].
#[inline]
pub(crate) fn touch(entity_num: i32) {
    if TOUCH_ON.with(Cell::get) {
        TOUCHED.with(|t| {
            let mut v = t.borrow_mut();
            if !v.contains(&entity_num) {
                v.push(entity_num);
            }
        });
    }
}
