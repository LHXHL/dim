use std::time::Instant;

const RATE_WINDOW_SECS: f64 = 0.6;
const RESERVE_LAG_SECS: f64 = 0.3;
const CATCH_UP_SECS: f64 = 0.6;
const END_DRAIN_SECS: f64 = 0.4;
const MIN_CHARS_PER_SEC: f64 = 30.0;

#[derive(Debug, Clone)]
pub struct Reveal {
    shown_chars: usize,
    fractional_carry: f64,
    arrival_chars_per_sec: f64,
    seen_chars: usize,
    last: Instant,
}

impl Reveal {
    pub fn new(now: Instant) -> Self {
        Self {
            shown_chars: 0,
            fractional_carry: 0.0,
            arrival_chars_per_sec: 0.0,
            seen_chars: 0,
            last: now,
        }
    }

    pub fn advance(&mut self, now: Instant, total: usize, ended: bool) -> usize {
        let dt = now.saturating_duration_since(self.last).as_secs_f64();
        self.last = now;
        if dt > 0.0 {
            let arrived = total.saturating_sub(self.seen_chars) as f64;
            let alpha = 1.0 - (-dt / RATE_WINDOW_SECS).exp();
            self.arrival_chars_per_sec += alpha * (arrived / dt - self.arrival_chars_per_sec);
        }
        self.seen_chars = total;
        let waiting = total.saturating_sub(self.shown_chars) as f64;
        if waiting == 0.0 {
            self.fractional_carry = 0.0;
            return self.shown_chars;
        }
        let mut speed = self.arrival_chars_per_sec
            + (waiting - self.arrival_chars_per_sec * RESERVE_LAG_SECS) / CATCH_UP_SECS;
        if ended {
            speed = speed.max(waiting / END_DRAIN_SECS);
        }
        self.fractional_carry += speed.max(MIN_CHARS_PER_SEC) * dt;
        let step = (self.fractional_carry.floor() as usize).min(total - self.shown_chars);
        self.fractional_carry -= step as f64;
        self.shown_chars += step;
        self.shown_chars
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn bursty() -> Vec<usize> {
        let start = Instant::now();
        let mut reveal = Reveal::new(start);
        let mut steps = Vec::new();
        let mut before = 0;
        for frame in 1..=250 {
            let ms = frame * 16;
            let total = (ms as usize / 400 + 1) * 120;
            let shown = reveal.advance(start + Duration::from_millis(ms), total, false);
            steps.push(shown - before);
            before = shown;
        }
        steps
    }

    #[test]
    fn bursts_reveal_at_an_even_pace_near_the_stream_rate() {
        let steps = bursty();
        let settled = &steps[100..];
        assert!(settled.iter().all(|step| *step > 0), "{settled:?}");
        let mean = settled.iter().sum::<usize>() as f64 / settled.len() as f64;
        assert!((3.5..6.5).contains(&mean), "{mean}");
        let spread = settled.iter().max().unwrap() - settled.iter().min().unwrap();
        assert!(spread <= 6, "{settled:?}");
    }

    #[test]
    fn an_ended_stream_drains_quickly() {
        let start = Instant::now();
        let mut reveal = Reveal::new(start);
        reveal.advance(start + Duration::from_millis(16), 1_000, true);
        let shown = reveal.advance(start + Duration::from_millis(450), 1_000, true);
        assert_eq!(shown, 1_000);
    }
}
