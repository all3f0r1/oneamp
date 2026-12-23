//! The time of the track, elapsed or remaining.

#[derive(Debug, Clone, Copy, Default)]
pub struct Clock {
    /// Seconds.
    pub current: f32,
    /// 0 when it isn't known: a radio station has no end.
    pub total: f32,
    pub show_remaining: bool,
}

/// What a display shows of it.
#[derive(Debug, PartialEq, Eq)]
pub struct Reading {
    pub minus: bool,
    /// Up to 999.
    pub minutes: u32,
    pub seconds: u32,
}

impl Clock {
    pub fn reading(&self) -> Reading {
        let minus = self.show_remaining && self.total > 0.0;
        let secs = if minus {
            self.total - self.current
        } else {
            self.current
        };
        let secs = secs.max(0.0) as u32;
        Reading {
            minus,
            minutes: (secs / 60).min(999),
            seconds: secs % 60,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elapsed_and_remaining() {
        let read = |current, total, show_remaining| {
            let clock = Clock {
                current,
                total,
                show_remaining,
            };
            let Reading {
                minus,
                minutes,
                seconds,
            } = clock.reading();
            (minus, minutes, seconds)
        };
        assert_eq!(read(0.0, 0.0, false), (false, 0, 0));
        assert_eq!(read(313.9, 600.0, false), (false, 5, 13));
        assert_eq!(read(60.0, 240.0, true), (true, 3, 0));
        assert_eq!(read(9000.0, 9001.0, false), (false, 150, 0));
        assert_eq!(read(240.4, 240.0, true), (true, 0, 0));
        // Nothing remains to be counted of a station.
        assert_eq!(read(65.0, 0.0, true), (false, 1, 5));
    }
}
