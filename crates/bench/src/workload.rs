//! The realistic workload generator (step 3.01).
//!
//! The baseline benchmark (`main.rs`) drives raw postings against either
//! uniform accounts or one hot account. A real platform instead mixes
//! **payments, holds, reversals and reads**, and its payees are not uniform: a
//! few popular merchants take most of the traffic and serialise on their own
//! account row. This module produces that workload.
//!
//! It is **pure and deterministic**: given a seed it yields a reproducible
//! stream of abstract [`Op`]s — an operation kind plus payer/merchant indices
//! and an amount. The runner (`realistic.rs`) maps those indices to accounts
//! and drives the engine. Keeping the generator free of any database or engine
//! type is what lets it be unit-tested here, without PostgreSQL (deliverable
//! #4), and it is the knob the targets document's §4 mix turns into load.
//!
//! The baseline is untouched: this is an additive mode, selected with
//! `--workload realistic`, so both benchmarks remain for regression comparison.
//!
//! This covers the payment, hold, reversal and read paths. **Offline receipt
//! sync is deliberately not driven here**: its correctness is already covered
//! by step 2.14's deterministic simulation, and reaching it would duplicate the
//! offline settlement subsystem. See `docs/perf/increment-2-validation.md`.

use crate::Rng;

type Error = Box<dyn std::error::Error + Send + Sync>;
type Result<T> = std::result::Result<T, Error>;

/// One operation kind in the mix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum OpKind {
    /// A payment from a customer wallet to a (Zipf-popular) merchant.
    Payment,
    /// A hold on a customer wallet, then captured to the merchant or released.
    Hold,
    /// A reversal of one of this worker's earlier payments.
    Reversal,
    /// A balance read of a (Zipf-popular) merchant account.
    Read,
}

impl OpKind {
    pub(crate) const ALL: [OpKind; 4] = [
        OpKind::Payment,
        OpKind::Hold,
        OpKind::Reversal,
        OpKind::Read,
    ];

    pub(crate) fn name(self) -> &'static str {
        match self {
            OpKind::Payment => "payment",
            OpKind::Hold => "hold",
            OpKind::Reversal => "reversal",
            OpKind::Read => "read",
        }
    }

    fn parse(name: &str) -> Option<OpKind> {
        OpKind::ALL.into_iter().find(|k| k.name() == name)
    }
}

/// A Zipf distribution over `count` items: item 0 is the most popular, item
/// `count - 1` the least, with popularity falling as `1 / (rank + 1)^s`. A
/// larger `s` concentrates more traffic on the head; `s = 0` is uniform.
///
/// The normalised cumulative weights are precomputed once, so a draw is a
/// single uniform sample plus a binary search.
pub(crate) struct Zipf {
    /// Normalised cumulative weights; `cumulative[i]` is P(rank <= i).
    cumulative: Vec<f64>,
}

impl Zipf {
    pub(crate) fn new(count: u64, s: f64) -> Result<Zipf> {
        if count == 0 {
            return Err("a Zipf distribution needs at least one item".into());
        }
        if !(s.is_finite() && s >= 0.0) {
            return Err("the Zipf exponent must be finite and not negative".into());
        }
        let mut cumulative = Vec::with_capacity(usize::try_from(count)?);
        let mut sum = 0.0;
        for i in 0..count {
            sum += 1.0 / (i as f64 + 1.0).powf(s);
            cumulative.push(sum);
        }
        for c in &mut cumulative {
            *c /= sum;
        }
        Ok(Zipf { cumulative })
    }

    /// Draws a rank in `0..count`, skewed toward 0.
    pub(crate) fn sample(&self, rng: &mut Rng) -> u64 {
        let u = rng.unit();
        // The first index whose cumulative weight is >= u.
        let index = self
            .cumulative
            .partition_point(|&c| c < u)
            .min(self.cumulative.len() - 1);
        index as u64
    }
}

/// The operation mix: a weight per [`OpKind`]. Picks are weighted by these,
/// so `payment=70,read=20,reversal=10` sends roughly 70% payments.
pub(crate) struct Mix {
    weights: Vec<(OpKind, u32)>,
    total: u32,
}

impl Mix {
    /// The default realistic mix: payments dominate, with holds, reads and
    /// some reversals. Offline sync is staged. Used by the tests; the runnable
    /// default lives in `main.rs`'s `Config`.
    #[cfg(test)]
    pub(crate) fn default_realistic() -> Mix {
        Mix::parse("payment=60,hold=15,read=15,reversal=10").expect("the default mix is valid")
    }

    /// Parses `kind=weight,kind=weight,...`, e.g. `payment=70,read=30`.
    pub(crate) fn parse(spec: &str) -> Result<Mix> {
        let mut weights: Vec<(OpKind, u32)> = Vec::new();
        for part in spec.split(',') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            let (name, weight) = part
                .split_once('=')
                .ok_or_else(|| format!("expected kind=weight, got {part:?}"))?;
            let kind = OpKind::parse(name.trim()).ok_or_else(|| {
                format!(
                    "unknown op {:?}; use payment, hold, reversal or read",
                    name.trim()
                )
            })?;
            if weights.iter().any(|(k, _)| *k == kind) {
                return Err(format!("{} appears twice in the mix", kind.name()).into());
            }
            weights.push((kind, weight.trim().parse()?));
        }
        let total: u32 = weights.iter().map(|(_, w)| *w).sum();
        if total == 0 {
            return Err("the mix weights sum to zero".into());
        }
        Ok(Mix { weights, total })
    }

    /// Picks an op kind, weighted by the mix.
    pub(crate) fn pick(&self, rng: &mut Rng) -> OpKind {
        let mut r = rng.below(u64::from(self.total)) as u32;
        for (kind, weight) in &self.weights {
            if r < *weight {
                return *kind;
            }
            r -= *weight;
        }
        // Unreachable: r < total and the weights sum to total.
        self.weights.last().expect("mix is non-empty").0
    }

    /// The configured share of `kind`, in `0.0..=1.0` (0 if absent).
    #[cfg(test)]
    pub(crate) fn share(&self, kind: OpKind) -> f64 {
        let weight = self
            .weights
            .iter()
            .find(|(k, _)| *k == kind)
            .map(|(_, w)| *w)
            .unwrap_or(0);
        f64::from(weight) / f64::from(self.total)
    }
}

/// One generated operation. Indices are resolved to accounts by the runner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Op {
    pub kind: OpKind,
    /// Payer wallet index, uniform in `0..wallets`.
    pub payer: u64,
    /// Merchant index, Zipf-skewed in `0..merchants`.
    pub merchant: u64,
    /// Amount in santim, small so no wallet runs out.
    pub amount: i64,
}

/// The configured generator: wallets, a Zipf merchant distribution and a mix.
pub(crate) struct Workload {
    wallets: u64,
    merchants: Zipf,
    mix: Mix,
}

impl Workload {
    pub(crate) fn new(wallets: u64, merchants: u64, skew: f64, mix: Mix) -> Result<Workload> {
        if wallets < 8 {
            return Err("the workload needs at least 8 wallets".into());
        }
        if merchants == 0 {
            return Err("the workload needs at least one merchant".into());
        }
        Ok(Workload {
            wallets,
            merchants: Zipf::new(merchants, skew)?,
            mix,
        })
    }

    /// The next operation in the stream.
    pub(crate) fn next(&self, rng: &mut Rng) -> Op {
        let kind = self.mix.pick(rng);
        let payer = rng.below(self.wallets);
        let merchant = self.merchants.sample(rng);
        let amount = 1 + i64::try_from(rng.below(100)).expect("below(100) fits in i64");
        Op {
            kind,
            payer,
            merchant,
            amount,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts(samples: impl Iterator<Item = u64>, slots: usize) -> Vec<u64> {
        let mut c = vec![0u64; slots];
        for s in samples {
            c[s as usize] += 1;
        }
        c
    }

    #[test]
    fn zipf_stays_in_range_and_is_skewed_to_the_head() -> Result<()> {
        let zipf = Zipf::new(10, 1.0)?;
        let mut rng = Rng(1);
        let c = counts((0..100_000).map(|_| zipf.sample(&mut rng)), 10);
        // Every draw is a valid rank.
        assert_eq!(c.iter().sum::<u64>(), 100_000);
        // The head is far more popular than the tail.
        assert!(c[0] > c[9] * 3, "head {} vs tail {}", c[0], c[9]);
        // Popularity falls from head to tail.
        assert!(c[0] > c[4]);
        assert!(c[4] > c[9]);
        Ok(())
    }

    #[test]
    fn zipf_with_zero_exponent_is_roughly_uniform() -> Result<()> {
        let zipf = Zipf::new(8, 0.0)?;
        let mut rng = Rng(42);
        let c = counts((0..80_000).map(|_| zipf.sample(&mut rng)), 8);
        for count in c {
            // Each of 8 slots should get ~10,000; generous band for noise.
            assert!((8_500..=11_500).contains(&count), "count {count}");
        }
        Ok(())
    }

    #[test]
    fn zipf_rejects_bad_input() {
        assert!(Zipf::new(0, 1.0).is_err());
        assert!(Zipf::new(10, -1.0).is_err());
        assert!(Zipf::new(10, f64::NAN).is_err());
    }

    #[test]
    fn mix_picks_match_configured_shares() -> Result<()> {
        let mix = Mix::parse("payment=50,read=30,reversal=20")?;
        let mut rng = Rng(7);
        let n = 200_000u64;
        let mut seen = std::collections::BTreeMap::new();
        for _ in 0..n {
            *seen.entry(mix.pick(&mut rng)).or_insert(0u64) += 1;
        }
        for kind in OpKind::ALL {
            let observed = *seen.get(&kind).unwrap_or(&0) as f64 / n as f64;
            let expected = mix.share(kind);
            assert!(
                (observed - expected).abs() < 0.01,
                "{}: observed {observed:.3} vs expected {expected:.3}",
                kind.name()
            );
        }
        Ok(())
    }

    #[test]
    fn mix_parsing_rejects_bad_specs() {
        assert!(Mix::parse("payment=0,read=0").is_err()); // sums to zero
        assert!(Mix::parse("payment").is_err()); // no weight
        assert!(Mix::parse("teleport=10").is_err()); // unknown kind
        assert!(Mix::parse("payment=10,payment=5").is_err()); // duplicate
        assert!(Mix::parse("payment=five").is_err()); // non-numeric
        assert!(Mix::default_realistic().share(OpKind::Payment) > 0.0);
    }

    #[test]
    fn workload_ops_are_in_range() -> Result<()> {
        let workload = Workload::new(1_000, 5_000, 1.0, Mix::default_realistic())?;
        let mut rng = Rng(3);
        for _ in 0..50_000 {
            let op = workload.next(&mut rng);
            assert!(op.payer < 1_000);
            assert!(op.merchant < 5_000);
            assert!((1..=100).contains(&op.amount));
        }
        Ok(())
    }

    #[test]
    fn workload_is_deterministic_for_a_seed() -> Result<()> {
        let make = || Workload::new(64, 200, 1.0, Mix::default_realistic());
        let a: Vec<Op> = {
            let w = make()?;
            let mut rng = Rng(99);
            (0..1_000).map(|_| w.next(&mut rng)).collect()
        };
        let b: Vec<Op> = {
            let w = make()?;
            let mut rng = Rng(99);
            (0..1_000).map(|_| w.next(&mut rng)).collect()
        };
        assert_eq!(a, b);
        Ok(())
    }

    #[test]
    fn workload_rejects_bad_sizes() {
        assert!(Workload::new(4, 100, 1.0, Mix::default_realistic()).is_err());
        assert!(Workload::new(64, 0, 1.0, Mix::default_realistic()).is_err());
    }
}
