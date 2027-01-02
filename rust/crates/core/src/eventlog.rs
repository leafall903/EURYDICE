//! Opt-in compact matrix event log sink gated by atomic flags.
//!
//! Provenance: modeled after OpenWatch `internal/game/eventlog/eventlog.go`
//! (`OpenWatch Snapshot License 1.0`, commit `45b5c2ce`). Unlike the Go global
//! boolean and mutex-guarded callback, this sink checks an `AtomicBool` before
//! evaluating formatting arguments via [`matrix_event!`], giving zero
//! formatting overhead when disabled while remaining compatible with
//! `orpheus_core::log_debug!` structured logging.

use std::{
    fmt,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

/// Environment variable that enables compact `matrix: ...` event emission (`=1`).
pub const MATRIX_LOG_ENV: &str = "ORPHEUS_MATRIX_LOG";
/// Environment variable that enables verbose ray diagnostics when matrix logging is active (`=1`).
pub const MATRIX_RAYS_ENV: &str = "ORPHEUS_MATRIX_RAYS";

type EventSink = Box<dyn Fn(&str) + Send + Sync + 'static>;

static MATRIX_LOG_ENABLED: AtomicBool = AtomicBool::new(false);
static MATRIX_RAYS_ENABLED: AtomicBool = AtomicBool::new(false);
static SINK: Mutex<Option<EventSink>> = Mutex::new(None);

/// Initialize matrix eventlog flags from `ORPHEUS_MATRIX_LOG` and `ORPHEUS_MATRIX_RAYS`.
pub fn init_from_env() {
    let on = std::env::var(MATRIX_LOG_ENV).is_ok_and(|value| value.trim() == "1");
    let rays = std::env::var(MATRIX_RAYS_ENV).is_ok_and(|value| value.trim() == "1");
    set_enabled(on);
    set_rays_enabled(rays);
}

/// Enable or disable matrix event emission globally.
pub fn set_enabled(enabled: bool) {
    MATRIX_LOG_ENABLED.store(enabled, Ordering::Release);
}

/// Return `true` when matrix event emission is enabled.
#[inline]
pub fn enabled() -> bool {
    MATRIX_LOG_ENABLED.load(Ordering::Acquire)
}

/// Enable or disable verbose matrix ray event emission (only active when [`enabled`] is `true`).
pub fn set_rays_enabled(enabled: bool) {
    MATRIX_RAYS_ENABLED.store(enabled, Ordering::Release);
}

/// Return `true` when both matrix event emission and verbose ray diagnostics are enabled.
#[inline]
pub fn rays_enabled() -> bool {
    enabled() && MATRIX_RAYS_ENABLED.load(Ordering::Acquire)
}

/// Install the callback that receives formatted `"matrix: ..."` lines.
pub fn set_sink(sink: impl Fn(&str) + Send + Sync + 'static) {
    if let Ok(mut slot) = SINK.lock() {
        *slot = Some(Box::new(sink));
    }
}

/// Remove the currently installed eventlog sink.
pub fn clear_sink() {
    if let Ok(mut slot) = SINK.lock() {
        *slot = None;
    }
}

/// Format and dispatch a `"matrix: ..."` event line when enabled and a sink is installed.
pub fn emit(args: fmt::Arguments<'_>) {
    if !enabled() {
        return;
    }
    let Ok(slot) = SINK.lock() else {
        return;
    };
    let Some(sink) = slot.as_ref() else {
        return;
    };
    let line = format!("matrix: {args}");
    sink(&line);
}

/// Emit a compact `matrix: ...` event without evaluating arguments when disabled.
#[macro_export]
macro_rules! matrix_event {
    ($($arg:tt)+) => {
        if $crate::eventlog::enabled() {
            $crate::eventlog::emit(format_args!($($arg)+));
        }
    };
}

/// Record the start of an ability state run.
pub fn ability_begin(button: i32, graph: u32, node: i32, ends: &str, cool: &str, entity: u32) {
    matrix_event!(
        "ability begin button={button} graph={graph:X} node={node} ends={ends} cool={cool} entity={entity}"
    );
}

/// Record the end of an ability state run.
pub fn ability_end(button: i32) {
    matrix_event!("ability end button={button}");
}

/// Record the start of an ability cooldown.
pub fn cooldown_start(button: i32, seconds: f64) {
    matrix_event!("cooldown start button={button} seconds={seconds:.3}");
}

/// Record positive damage dealt from `by` (`from`) to `on` (`to`).
pub fn damaged(amount: f64, from: &str, by: u32, to: &str, on: u32) {
    if amount > 0.0 {
        matrix_event!("damage amount={amount:.2} from={from} by={by} to={to} on={on}");
    }
}

/// Record positive healing applied.
pub fn healed(amount: f64) {
    if amount > 0.0 {
        matrix_event!("heal amount={amount:.2}");
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use super::*;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn lock_and_reset() -> std::sync::MutexGuard<'static, ()> {
        let guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_enabled(false);
        set_rays_enabled(false);
        clear_sink();
        guard
    }

    #[test]
    fn disabled_eventlog_skips_argument_evaluation_and_sink() {
        let _guard = lock_and_reset();
        let eval_count = AtomicUsize::new(0);
        let received = Arc::new(Mutex::new(Vec::<String>::new()));
        let captured = Arc::clone(&received);
        set_sink(move |line| {
            if let Ok(mut lines) = captured.lock() {
                lines.push(line.to_owned());
            }
        });

        matrix_event!("expensive={}", {
            eval_count.fetch_add(1, Ordering::Relaxed);
            42
        });

        assert_eq!(eval_count.load(Ordering::Relaxed), 0);
        assert!(received.lock().expect("lock captured").is_empty());
        clear_sink();
    }

    #[test]
    fn enabled_eventlog_formats_matrix_prefix_and_typed_helpers() {
        let _guard = lock_and_reset();
        let received = Arc::new(Mutex::new(Vec::<String>::new()));
        let captured = Arc::clone(&received);
        set_sink(move |line| {
            if let Ok(mut lines) = captured.lock() {
                lines.push(line.to_owned());
            }
        });
        set_enabled(true);

        matrix_event!("custom key={}", 7);
        ability_begin(1, 0x0B2F, 0, "stop", "cooldown", 99);
        cooldown_start(1, 4.5);
        ability_end(1);
        damaged(0.0, "client", 1, "bot", 2);
        damaged(25.5, "client", 1, "bot", 2);
        healed(-1.0);
        healed(12.25);

        let lines = received.lock().expect("lock captured");
        assert_eq!(
            lines.as_slice(),
            &[
                "matrix: custom key=7".to_owned(),
                "matrix: ability begin button=1 graph=B2F node=0 ends=stop cool=cooldown entity=99"
                    .to_owned(),
                "matrix: cooldown start button=1 seconds=4.500".to_owned(),
                "matrix: ability end button=1".to_owned(),
                "matrix: damage amount=25.50 from=client by=1 to=bot on=2".to_owned(),
                "matrix: heal amount=12.25".to_owned(),
            ]
        );
        drop(lines);
        set_enabled(false);
        clear_sink();
    }

    #[test]
    fn rays_flag_requires_matrix_enabled() {
        let _guard = lock_and_reset();
        set_rays_enabled(true);
        assert!(!rays_enabled());

        set_enabled(true);
        assert!(rays_enabled());

        set_enabled(false);
        assert!(!rays_enabled());
    }
}
