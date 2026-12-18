/// Summary statistics for a non-empty set of finite measurements.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stats {
    pub count: usize,
    pub min: f64,
    pub median: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
}

/// Computes `min`, `median`, `p95`, `p99`, and `max` using linear interpolation
/// on the sorted finite samples. Returns `None` if no finite samples exist.
pub fn summarize(samples: &[f64]) -> Option<Stats> {
    let mut sorted: Vec<f64> = samples.iter().copied().filter(|v| v.is_finite()).collect();
    if sorted.is_empty() {
        return None;
    }
    sorted.sort_by(f64::total_cmp);

    let count = sorted.len();
    let min = sorted[0];
    let max = sorted[count - 1];
    let median = percentile_sorted(&sorted, 50.0);
    let p95 = percentile_sorted(&sorted, 95.0);
    let p99 = percentile_sorted(&sorted, 99.0);

    Some(Stats {
        count,
        min,
        median,
        p95,
        p99,
        max,
    })
}

fn percentile_sorted(sorted: &[f64], p: f64) -> f64 {
    debug_assert!(!sorted.is_empty());
    if sorted.len() == 1 {
        return sorted[0];
    }
    let rank = (p / 100.0) * ((sorted.len() - 1) as f64);
    let lo = rank.floor() as usize;
    let hi = rank.ceil() as usize;
    let frac = rank - (lo as f64);
    sorted[lo] + frac * (sorted[hi] - sorted[lo])
}

#[cfg(test)]
mod tests {
    use super::summarize;

    #[test]
    fn empty_and_non_finite_return_none() {
        assert!(summarize(&[]).is_none());
        assert!(summarize(&[f64::NAN, f64::INFINITY, f64::NEG_INFINITY]).is_none());
    }

    #[test]
    fn single_sample() {
        let s = summarize(&[4.25]).unwrap();
        assert_eq!(s.count, 1);
        assert_eq!(s.min, 4.25);
        assert_eq!(s.median, 4.25);
        assert_eq!(s.p95, 4.25);
        assert_eq!(s.p99, 4.25);
        assert_eq!(s.max, 4.25);
    }

    #[test]
    fn even_and_odd_counts_with_known_percentiles() {
        let samples: Vec<f64> = (1..=101).rev().map(|v| v as f64).collect();
        let s = summarize(&samples).unwrap();
        assert_eq!(s.count, 101);
        assert!((s.min - 1.0).abs() < 1e-12);
        assert!((s.median - 51.0).abs() < 1e-12);
        assert!((s.p95 - 96.0).abs() < 1e-12);
        assert!((s.p99 - 100.0).abs() < 1e-12);
        assert!((s.max - 101.0).abs() < 1e-12);

        let even = summarize(&[10.0, 2.0, 6.0, 4.0]).unwrap();
        assert_eq!(even.count, 4);
        assert!((even.min - 2.0).abs() < 1e-12);
        assert!((even.median - 5.0).abs() < 1e-12);
        assert!((even.max - 10.0).abs() < 1e-12);
    }

    #[test]
    fn ignores_non_finite_entries() {
        let s = summarize(&[f64::NAN, 1.0, f64::INFINITY, 3.0, 5.0]).unwrap();
        assert_eq!(s.count, 3);
        assert!((s.min - 1.0).abs() < 1e-12);
        assert!((s.median - 3.0).abs() < 1e-12);
        assert!((s.max - 5.0).abs() < 1e-12);
    }
}
