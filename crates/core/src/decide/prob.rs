//! Probabilities from log-probabilities, exactly.

/// `ln Σ exp(x)` without overflow or underflow: `max + ln Σ exp(x − max)`.
/// −∞ for nothing, or for only −∞.
pub fn log_sum_exp(xs: &[f64]) -> f64 {
    let max = xs.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if max.is_infinite() {
        return max;
    }
    max + xs.iter().map(|x| (x - max).exp()).sum::<f64>().ln()
}

/// `exp(x − log_sum_exp(x))`: a distribution that sums to 1. `None` when
/// every value is −∞ (or there are none), or one is NaN or +∞.
pub fn softmax(logits: &[f64]) -> Option<Vec<f64>> {
    if logits.iter().any(|x| x.is_nan() || *x == f64::INFINITY) {
        return None;
    }
    let lse = log_sum_exp(logits);
    if !lse.is_finite() {
        return None;
    }
    Some(logits.iter().map(|x| (x - lse).exp()).collect())
}

/// What a server listed for one next token: its most likely tokens with
/// their log-probabilities.
#[derive(Clone, Debug, PartialEq)]
pub struct Listed {
    /// Each choice's log-probability: the log-sum-exp of the listed tokens
    /// that spell it (`A` and ` A` are different tokens with the same
    /// meaning). `None` when none was listed.
    pub per_choice: Vec<Option<f64>>,
    /// The lowest log-probability listed: a token that was not listed had
    /// at most this.
    pub floor: f64,
    /// The total probability of every token listed, choices or not.
    pub mass: f64,
}

impl Listed {
    /// Collect `tokens` (text, log-probability) into choices: `choice_of`
    /// says which choice a token spells, if any.
    pub fn collect<'a>(
        tokens: impl IntoIterator<Item = (&'a str, f64)>,
        n_choices: usize,
        choice_of: impl Fn(&str) -> Option<usize>,
    ) -> Result<Listed, String> {
        let mut per: Vec<Vec<f64>> = vec![Vec::new(); n_choices];
        let mut all = Vec::new();
        for (text, lp) in tokens {
            if lp.is_nan() || lp > 1e-9 {
                return Err(format!("{lp} is not a log-probability"));
            }
            let lp = lp.min(0.0);
            all.push(lp);
            if let Some(i) = choice_of(text).filter(|i| *i < n_choices) {
                per[i].push(lp);
            }
        }
        if all.is_empty() {
            return Err("no token was listed".into());
        }
        Ok(Listed {
            per_choice: per
                .iter()
                .map(|v| (!v.is_empty()).then(|| log_sum_exp(v)))
                .collect(),
            floor: all.iter().copied().fold(f64::INFINITY, f64::min),
            mass: log_sum_exp(&all).exp().min(1.0),
        })
    }

    /// The choices' distribution, and their coverage (the share of the
    /// token's probability the choices had, among everything it could have
    /// been). `None` when no choice was listed: the model meant to say
    /// something else.
    ///
    /// A listed choice keeps its exact probability. An unlisted one is
    /// given the most it could have had: as much as the lowest listed
    /// token, and no more than its share of what the list leaves. So the
    /// best choice's probability is never overstated by the list being
    /// short.
    pub fn choice_probs(&self) -> Option<(Vec<f64>, f64)> {
        let listed: Vec<f64> = self.per_choice.iter().flatten().copied().collect();
        if listed.is_empty() {
            return None;
        }
        let unlisted = self.per_choice.len() - listed.len();
        let left = (1.0 - self.mass).max(0.0);
        let cap = if unlisted == 0 {
            0.0
        } else {
            self.floor.exp().min(left / unlisted as f64)
        };
        let cap_lp = if cap > 0.0 {
            cap.ln()
        } else {
            f64::NEG_INFINITY
        };
        let logits: Vec<f64> = self
            .per_choice
            .iter()
            .map(|l| l.unwrap_or(cap_lp))
            .collect();
        let coverage = log_sum_exp(&listed).exp().min(1.0);
        softmax(&logits).map(|p| (p, coverage))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-12
    }

    #[test]
    fn log_sum_exp_is_stable_at_any_scale() {
        assert!(close(log_sum_exp(&[1000.0, 1000.0]), 1000.0 + 2f64.ln()));
        assert!(close(log_sum_exp(&[-1000.0, -1000.0]), -1000.0 + 2f64.ln()));
        assert!(close(log_sum_exp(&[0.0, f64::NEG_INFINITY]), 0.0));
        assert_eq!(log_sum_exp(&[]), f64::NEG_INFINITY);
        assert_eq!(log_sum_exp(&[f64::NEG_INFINITY; 2]), f64::NEG_INFINITY);
        let p = softmax(&[1000.0, 1000.0 + 3f64.ln()]).unwrap();
        assert!(close(p[0], 0.25) && close(p[1], 0.75), "{p:?}");
        assert!(softmax(&[f64::NEG_INFINITY]).is_none());
        assert!(softmax(&[0.0, f64::NAN]).is_none());
    }

    #[test]
    fn tokens_that_spell_the_same_choice_are_added() {
        let toks = [("A", 0.6f64.ln()), (" A", 0.1f64.ln()), ("B", 0.2f64.ln())];
        let l = Listed::collect(toks, 2, |t| match t.trim() {
            "A" => Some(0),
            "B" => Some(1),
            _ => None,
        })
        .unwrap();
        assert!(close(l.per_choice[0].unwrap(), 0.7f64.ln()));
        assert!(close(l.mass, 0.9));
        let (p, coverage) = l.choice_probs().unwrap();
        assert!(close(p[0], 0.7 / 0.9) && close(p[1], 0.2 / 0.9), "{p:?}");
        assert!(close(coverage, 0.9));
    }

    #[test]
    fn an_unlisted_choice_gets_the_most_it_could_have_had() {
        // B was not listed: it had at most the floor (0.01), and at most
        // what the list leaves (0.04).
        let toks = [("A", 0.9f64.ln()), ("x", 0.05f64.ln()), ("y", 0.01f64.ln())];
        let pick = |t: &str| (t == "A").then_some(0);
        let l = Listed::collect(toks, 2, pick).unwrap();
        let (p, coverage) = l.choice_probs().unwrap();
        assert!(close(p[1], 0.01 / 0.91), "{p:?}");
        assert!(close(coverage, 0.9));
        // Here the list leaves less than the floor: 0.001.
        let toks = [("A", 0.949f64.ln()), ("x", 0.05f64.ln())];
        let l = Listed::collect(toks, 2, pick).unwrap();
        let (p, _) = l.choice_probs().unwrap();
        assert!((p[1] - 0.001 / 0.95).abs() < 1e-9, "{p:?}");
        // Two unlisted choices share what is left.
        let l = Listed::collect(toks, 3, pick).unwrap();
        let (p, _) = l.choice_probs().unwrap();
        assert!((p[1] - 0.0005 / 0.95).abs() < 1e-9, "{p:?}");
        assert!((p[1] - p[2]).abs() < 1e-15);
    }

    #[test]
    fn no_listed_choice_is_no_answer() {
        let l = Listed::collect([("The", -0.1), ("I", -3.0)], 2, |_| None).unwrap();
        assert!(l.choice_probs().is_none());
        assert!(Listed::collect([], 2, |_| Some(0)).is_err());
        assert!(Listed::collect([("A", 0.5)], 2, |_| Some(0)).is_err());
        assert!(Listed::collect([("A", f64::NAN)], 2, |_| Some(0)).is_err());
    }
}
