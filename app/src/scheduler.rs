use std::time::Duration;

const AUTOSAVE: Duration = Duration::from_millis(750);
const CHECK: Duration = Duration::from_secs(720);
const VISIBLE_IDLE: Duration = Duration::from_secs(1);
const VISIBLE_BUSY: Duration = Duration::from_millis(100);
const HIDDEN_BUSY: Duration = Duration::from_millis(250);

#[allow(dead_code)]
pub struct SchedulerInput {
    pub window_hidden: bool,
    pub busy: bool,
    pub dirty: bool,
    pub since_save: Duration,
    pub since_check: Duration,
    pub automatic_checks: bool,
    pub discovery_retry_ready: bool,
}

#[allow(dead_code)]
pub fn next_delay(input: SchedulerInput) -> Option<Duration> {
    if input.discovery_retry_ready {
        return Some(Duration::ZERO);
    }

    let polling = match (input.window_hidden, input.busy) {
        (true, false) => None,
        (true, true) => Some(HIDDEN_BUSY),
        (false, false) => Some(VISIBLE_IDLE),
        (false, true) => Some(VISIBLE_BUSY),
    };
    [
        input
            .dirty
            .then(|| AUTOSAVE.saturating_sub(input.since_save)),
        input
            .automatic_checks
            .then(|| CHECK.saturating_sub(input.since_check)),
        polling,
    ]
    .into_iter()
    .flatten()
    .min()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_idle_window_has_no_periodic_repaint() {
        assert_eq!(
            next_delay(SchedulerInput {
                window_hidden: true,
                busy: false,
                dirty: false,
                since_save: Duration::from_secs(10),
                since_check: Duration::from_secs(10),
                automatic_checks: false,
                discovery_retry_ready: false,
            }),
            None
        );
    }

    #[test]
    fn hidden_dirty_window_wakes_at_the_autosave_deadline() {
        assert_eq!(
            next_delay(SchedulerInput {
                window_hidden: true,
                busy: false,
                dirty: true,
                since_save: Duration::from_millis(500),
                since_check: Duration::from_secs(10),
                automatic_checks: false,
                discovery_retry_ready: false,
            }),
            Some(Duration::from_millis(250))
        );
    }

    #[test]
    fn hidden_busy_window_polls_every_250_ms() {
        assert_eq!(
            next_delay(SchedulerInput {
                window_hidden: true,
                busy: true,
                dirty: false,
                since_save: Duration::from_secs(10),
                since_check: Duration::from_secs(10),
                automatic_checks: false,
                discovery_retry_ready: false,
            }),
            Some(Duration::from_millis(250))
        );
    }

    #[test]
    fn visible_busy_window_polls_every_100_ms() {
        assert_eq!(
            next_delay(SchedulerInput {
                window_hidden: false,
                busy: true,
                dirty: false,
                since_save: Duration::from_secs(10),
                since_check: Duration::from_secs(10),
                automatic_checks: false,
                discovery_retry_ready: false,
            }),
            Some(Duration::from_millis(100))
        );
    }

    #[test]
    fn visible_idle_window_repaints_every_second() {
        assert_eq!(
            next_delay(SchedulerInput {
                window_hidden: false,
                busy: false,
                dirty: false,
                since_save: Duration::from_secs(10),
                since_check: Duration::from_secs(10),
                automatic_checks: false,
                discovery_retry_ready: false,
            }),
            Some(Duration::from_secs(1))
        );
    }

    #[test]
    fn automatic_check_uses_the_twelve_minute_deadline() {
        assert_eq!(
            next_delay(SchedulerInput {
                window_hidden: true,
                busy: false,
                dirty: false,
                since_save: Duration::from_secs(10),
                since_check: Duration::ZERO,
                automatic_checks: true,
                discovery_retry_ready: false,
            }),
            Some(Duration::from_secs(720))
        );
    }

    #[test]
    fn nearest_deadline_wins() {
        assert_eq!(
            next_delay(SchedulerInput {
                window_hidden: true,
                busy: false,
                dirty: true,
                since_save: Duration::from_millis(500),
                since_check: Duration::from_secs(719),
                automatic_checks: true,
                discovery_retry_ready: false,
            }),
            Some(Duration::from_millis(250))
        );
    }

    #[test]
    fn hidden_busy_polling_beats_future_update_check_deadline() {
        assert_eq!(
            next_delay(SchedulerInput {
                window_hidden: true,
                busy: true,
                dirty: false,
                since_save: Duration::ZERO,
                since_check: Duration::from_secs(719),
                automatic_checks: true,
                discovery_retry_ready: false,
            }),
            Some(Duration::from_millis(250))
        );
    }

    #[test]
    fn visible_idle_autosave_deadline_beats_polling() {
        assert_eq!(
            next_delay(SchedulerInput {
                window_hidden: false,
                busy: false,
                dirty: true,
                since_save: Duration::from_millis(500),
                since_check: Duration::ZERO,
                automatic_checks: false,
                discovery_retry_ready: false,
            }),
            Some(Duration::from_millis(250))
        );
    }

    #[test]
    fn overdue_deadlines_wake_immediately() {
        assert_eq!(
            next_delay(SchedulerInput {
                window_hidden: true,
                busy: false,
                dirty: true,
                since_save: Duration::from_millis(800),
                since_check: Duration::from_secs(721),
                automatic_checks: true,
                discovery_retry_ready: false,
            }),
            Some(Duration::ZERO)
        );
    }

    #[test]
    fn ready_discovery_retry_wakes_immediately() {
        assert_eq!(
            next_delay(SchedulerInput {
                window_hidden: false,
                busy: true,
                dirty: false,
                since_save: Duration::ZERO,
                since_check: Duration::ZERO,
                automatic_checks: false,
                discovery_retry_ready: true,
            }),
            Some(Duration::ZERO)
        );
    }

    #[test]
    fn hidden_idle_ready_discovery_retry_wakes_immediately() {
        assert_eq!(
            next_delay(SchedulerInput {
                window_hidden: true,
                busy: false,
                dirty: false,
                since_save: Duration::ZERO,
                since_check: Duration::ZERO,
                automatic_checks: false,
                discovery_retry_ready: true,
            }),
            Some(Duration::ZERO)
        );
    }
}
