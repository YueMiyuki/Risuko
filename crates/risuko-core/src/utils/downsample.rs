#[derive(Debug, Clone)]
pub struct TimeBucket<T> {
    pub time: f64,
    pub items: Vec<T>,
}

pub fn bucket_by_time<T: Clone, F: Fn(&T) -> f64>(
    items: &[T],
    max: usize,
    step: f64,
    time_of: F,
) -> Vec<TimeBucket<T>> {
    if items.is_empty() {
        return Vec::new();
    }
    let limit = max.max(2);
    let start = time_of(&items[0]);
    let end = time_of(&items[items.len() - 1]);
    let span = end - start;
    let width = step.max(span / (limit as f64));
    let dense = items.len() > limit;

    let mut buckets: Vec<TimeBucket<T>> = Vec::new();
    let mut slot: isize = -1;
    let mut first = 0.0;

    for item in items {
        let at = time_of(item);
        let next: isize = if dense {
            if span > 0.0 {
                ((((at - start) / span) * (limit as f64)).floor() as isize)
                    .clamp(0, (limit - 1) as isize)
            } else {
                0
            }
        } else {
            slot + 1
        };
        if next != slot {
            buckets.push(TimeBucket {
                time: at,
                items: Vec::new(),
            });
            slot = next;
            first = at;
        }
        if let Some(bucket) = buckets.last_mut() {
            bucket.items.push(item.clone());
            bucket.time = (first + at) / 2.0;
        }
    }

    let mut filled: Vec<TimeBucket<T>> = Vec::with_capacity(buckets.len());
    for bucket in buckets {
        if let Some(previous) = filled.last() {
            if bucket.time - previous.time > width * 2.0 {
                let prev_t = previous.time;
                filled.push(TimeBucket {
                    time: prev_t + width,
                    items: Vec::new(),
                });
                filled.push(TimeBucket {
                    time: bucket.time - width,
                    items: Vec::new(),
                });
            }
        }
        filled.push(bucket);
    }
    filled
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downsamples_dense_series_and_inserts_gap_zeros() {
        let pts: Vec<(f64, u64)> = (0..500).map(|i| (i as f64 * 60.0, i as u64)).collect();
        let out = bucket_by_time(&pts, 240, 60.0, |p| p.0);
        assert!(out.len() <= 240);

        let gapped = vec![(0.0, 10u64), (60.0, 20), (6000.0, 30)];
        let out_gap = bucket_by_time(&gapped, 240, 60.0, |p| p.0);
        assert!(out_gap.iter().any(|b| b.items.is_empty()));
    }
}
