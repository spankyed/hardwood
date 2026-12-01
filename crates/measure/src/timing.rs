//! How long each of a number of rounds took, and what to say of them.

use std::time::{Duration, Instant};

/// The time each round took, in order of length.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Timing {
    samples: Vec<Duration>,
}

impl Timing {
    /// The timing these samples make.
    ///
    /// # Panics
    ///
    /// If there are none: nothing can be said of no rounds.
    pub fn of(mut samples: Vec<Duration>) -> Timing {
        assert!(!samples.is_empty(), "a timing is of at least one round");
        samples.sort_unstable();
        Timing { samples }
    }

    /// Run `round` this many times and time each.
    pub fn measure(rounds: usize, mut round: impl FnMut()) -> Timing {
        Timing::of(
            (0..rounds)
                .map(|_| {
                    let began = Instant::now();
                    round();
                    began.elapsed()
                })
                .collect(),
        )
    }

    /// How many rounds were timed.
    pub fn rounds(&self) -> usize {
        self.samples.len()
    }

    /// The shortest round.
    pub fn least(&self) -> Duration {
        self.samples[0]
    }

    /// The longest round.
    pub fn most(&self) -> Duration {
        self.samples[self.samples.len() - 1]
    }

    /// The shortest time that at least this share of the rounds took no longer than: `0.5` is the median.
    ///
    /// # Panics
    ///
    /// If `share` is not above zero and at most one.
    pub fn within(&self, share: f64) -> Duration {
        assert!(share > 0.0 && share <= 1.0, "a share of the rounds is above zero and at most one");
        let rank = (share * self.samples.len() as f64).ceil() as usize;
        self.samples[rank.clamp(1, self.samples.len()) - 1]
    }

    /// The median round.
    pub fn median(&self) -> Duration {
        self.within(0.5)
    }

    /// The median, what nine rounds in ten stayed within, and the longest, as one phrase.
    pub fn phrase(&self) -> String {
        format!(
            "{} at the median, {} for nine in ten, {} at most",
            say(self.median()),
            say(self.within(0.9)),
            say(self.most())
        )
    }
}

/// A length of time in the unit that reads best: `412 ns`, `714.7 µs`, `9.82 ms`, `1.25 s`.
pub fn say(time: Duration) -> String {
    let nanos = time.as_nanos();
    if nanos < 1_000 {
        format!("{nanos} ns")
    } else if nanos < 1_000_000 {
        format!("{:.1} µs", nanos as f64 / 1e3)
    } else if nanos < 1_000_000_000 {
        format!("{:.2} ms", nanos as f64 / 1e6)
    } else {
        format!("{:.2} s", nanos as f64 / 1e9)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn micros(each: &[u64]) -> Timing {
        Timing::of(each.iter().map(|micros| Duration::from_micros(*micros)).collect())
    }

    #[test]
    fn the_samples_are_read_in_order_of_length_however_they_came() {
        let timing = micros(&[30, 10, 50, 20, 40]);
        assert_eq!(timing.rounds(), 5);
        assert_eq!(timing.least(), Duration::from_micros(10));
        assert_eq!(timing.most(), Duration::from_micros(50));
        assert_eq!(timing.median(), Duration::from_micros(30));
    }

    #[test]
    fn a_share_is_the_shortest_time_that_many_rounds_stayed_within() {
        let ten = micros(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        assert_eq!(ten.within(0.5), Duration::from_micros(5));
        assert_eq!(ten.within(0.9), Duration::from_micros(9));
        assert_eq!(ten.within(0.91), Duration::from_micros(10));
        assert_eq!(ten.within(1.0), Duration::from_micros(10));
        assert_eq!(ten.within(0.01), Duration::from_micros(1));
        let one = micros(&[7]);
        assert_eq!((one.median(), one.within(0.9)), (Duration::from_micros(7), Duration::from_micros(7)));
    }

    #[test]
    #[should_panic(expected = "at least one round")]
    fn no_rounds_make_no_timing() {
        let _ = Timing::of(Vec::new());
    }

    #[test]
    fn every_round_is_run_and_timed() {
        let mut runs = 0;
        let timing = Timing::measure(7, || runs += 1);
        assert_eq!((runs, timing.rounds()), (7, 7));
    }

    #[test]
    fn a_time_is_said_in_the_unit_that_reads_best() {
        assert_eq!(say(Duration::from_nanos(412)), "412 ns");
        assert_eq!(say(Duration::from_nanos(999)), "999 ns");
        assert_eq!(say(Duration::from_nanos(714_700)), "714.7 µs");
        assert_eq!(say(Duration::from_micros(9_820)), "9.82 ms");
        assert_eq!(say(Duration::from_millis(1_250)), "1.25 s");
        assert_eq!(
            micros(&[100, 200, 300]).phrase(),
            "200.0 µs at the median, 300.0 µs for nine in ten, 300.0 µs at most"
        );
    }
}
