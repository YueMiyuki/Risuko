use super::*;

pub(super) fn pipeline_bounds(configured: Option<usize>) -> (usize, usize) {
    let cap = configured
        .map(|value| value.clamp(1, ABSOLUTE_MAX_OUTSTANDING_PER_PEER))
        .unwrap_or(DEFAULT_ADAPTIVE_MAX_OUTSTANDING_PER_PEER);
    (DEFAULT_MAX_OUTSTANDING_PER_PEER.min(cap), cap)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PipelineAdjustment {
    SlowStart { target: usize, finished: bool },
    Rate { target: usize },
}

pub(super) fn pipeline_adjustment(
    slow_start: bool,
    delivered_since_growth: usize,
    delivered_chunks: u32,
    window: Duration,
    floor: usize,
    cap: usize,
    current: usize,
) -> Option<PipelineAdjustment> {
    if slow_start {
        let target = pipeline_slow_start_target(delivered_since_growth, current, cap)?;
        return Some(PipelineAdjustment::SlowStart {
            target,
            finished: target >= cap,
        });
    }
    (window >= PIPELINE_RATE_WINDOW).then(|| PipelineAdjustment::Rate {
        target: pipeline_target(delivered_chunks, window, floor, cap, current),
    })
}

pub(super) fn slow_start_rate(delivered_chunks: usize, window: Duration) -> f32 {
    delivered_chunks as f32 / window.as_secs_f32().max(0.001)
}

pub(super) fn slow_start_plateaued(previous_rate: f32, rate: f32) -> bool {
    previous_rate > 0.0 && rate < previous_rate * PIPELINE_SLOW_START_MIN_GAIN
}

pub(super) fn pipeline_slow_start_target(
    delivered_since_growth: usize,
    current: usize,
    cap: usize,
) -> Option<usize> {
    if current >= cap || delivered_since_growth < current {
        return None;
    }
    let target = current.saturating_mul(2).min(cap);
    (target > current).then_some(target)
}

pub(super) fn pipeline_target(
    delivered_chunks: u32,
    window: Duration,
    floor: usize,
    cap: usize,
    current: usize,
) -> usize {
    let secs = window.as_secs_f32().max(0.001);
    let rate = delivered_chunks as f32 / secs;
    let raw = ((rate * PIPELINE_TARGET_SECS).ceil() as usize).clamp(floor, cap);
    if raw > current {
        current
            .saturating_add(current.max(PIPELINE_ADDITIVE_GROWTH))
            .min(raw)
            .min(cap)
            .max(floor)
    } else {
        raw
    }
}

pub(super) fn shrink_pipeline(current: usize, floor: usize) -> usize {
    (current / 2).max(floor)
}
