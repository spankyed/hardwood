//! Numbers that look random and are the same on every run, so that a reading reads the same keys each time.

/// A sequence made from a seed.
pub struct Random(u64);

impl Random {
    /// The sequence `seed` gives. Zero is taken as one, since zero gives only zeroes.
    pub fn new(seed: u64) -> Random {
        Random(seed.max(1))
    }

    /// The next number.
    pub fn number(&mut self) -> u64 {
        // xorshift64*: three shifts and a multiply.
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    /// The next number below `bound`, which is above zero.
    pub fn below(&mut self, bound: u64) -> u64 {
        self.number() % bound
    }
}

#[cfg(test)]
mod tests {
    use super::Random;

    #[test]
    fn a_seed_gives_the_same_numbers_each_time_and_another_seed_gives_others() {
        let numbers = |seed| {
            let mut random = Random::new(seed);
            (0..8).map(|_| random.number()).collect::<Vec<_>>()
        };
        assert_eq!(numbers(7), numbers(7));
        assert_ne!(numbers(7), numbers(8));
        assert_eq!(numbers(0), numbers(1));
    }

    #[test]
    fn numbers_below_a_bound_are_below_it_and_spread_over_it() {
        let mut random = Random::new(42);
        let mut seen = [false; 10];
        for _ in 0..1000 {
            let number = random.below(10);
            assert!(number < 10);
            seen[number as usize] = true;
        }
        assert!(seen.iter().all(|seen| *seen));
    }
}
