use std::collections::HashSet;
use std::net::SocketAddr;
use std::time::Duration;

use tokio::net::UdpSocket;
use tokio::task::JoinSet;
use tokio::time::{timeout, timeout_at, Instant};

use super::{announce_on as announce, connect, Direct};
use crate::tracker::{is_valid_endpoint, AnnounceRequest, AnnounceResponse, TrackerError};

const MAX_ENDPOINTS_PER_FAMILY: usize = 4;
pub(super) const ENDPOINT_STAGGER: Duration = Duration::from_millis(250);
pub(super) const ENDPOINT_FAILOVER: Duration = Duration::from_secs(6);

pub(super) async fn race_endpoints(
    targets: Vec<SocketAddr>,
    host: &str,
    req: &AnnounceRequest,
    source: Option<SocketAddr>,
    url_data: Vec<u8>,
    stagger: Duration,
    failover: Duration,
) -> Result<AnnounceResponse, TrackerError> {
    if targets.is_empty() {
        return Err(TrackerError::Url(format!("no DNS result for {host}")));
    }
    let mut pending = limit_per_family(targets).into_iter();
    let mut attempts = JoinSet::new();
    let mut last_error = None;
    let mut give_up = None;
    loop {
        if attempts.is_empty() {
            let Some(target) = pending.next() else { break };
            attempts.spawn(connect_endpoint(target, source));
        }
        let result = tokio::select! {
            result = attempts.join_next() => result,
            _ = tokio::time::sleep(stagger), if !pending.as_slice().is_empty() => {
                if let Some(target) = pending.next() {
                    attempts.spawn(connect_endpoint(target, source));
                }
                continue;
            }
            _ = tokio::time::sleep_until(give_up.unwrap_or_else(Instant::now)), if give_up.is_some() => break,
        };
        match result {
            Some(Ok(Ok((sock, conn_id)))) => {
                let transport = Direct(&sock);
                let announcing = announce(&transport, conn_id, req, &url_data);
                let outcome = if attempts.is_empty() && pending.as_slice().is_empty() {
                    match give_up {
                        Some(deadline) => timeout_at(deadline, announcing)
                            .await
                            .unwrap_or(Err(TrackerError::Timeout)),
                        None => announcing.await,
                    }
                } else {
                    timeout(failover, announcing)
                        .await
                        .unwrap_or(Err(TrackerError::Timeout))
                };
                match outcome {
                    Ok(response) => return Ok(response),
                    Err(error) => {
                        keep_tracker_answer(&mut last_error, error);
                        give_up = Some(Instant::now() + failover);
                    }
                }
            }
            Some(Ok(Err(error))) => keep_tracker_answer(&mut last_error, error),
            Some(Err(error)) if error.is_cancelled() => {}
            Some(Err(error)) => keep_tracker_answer(
                &mut last_error,
                TrackerError::Io(std::io::Error::other(format!(
                    "UDP tracker endpoint task failed: {error}"
                ))),
            ),
            None => {}
        }
    }
    Err(last_error
        .unwrap_or_else(|| TrackerError::Url(format!("no usable DNS endpoint for {host}"))))
}

pub(super) fn keep_tracker_answer(last: &mut Option<TrackerError>, error: TrackerError) {
    if !matches!(last, Some(TrackerError::Rejected { .. })) {
        *last = Some(error);
    }
}

pub(super) fn limit_per_family(targets: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let (mut v4, mut v6) = (0usize, 0usize);
    targets
        .into_iter()
        .filter(|target| {
            let taken = if target.is_ipv4() { &mut v4 } else { &mut v6 };
            *taken += 1;
            *taken <= MAX_ENDPOINTS_PER_FAMILY
        })
        .collect()
}

pub(super) fn dedupe_endpoints(endpoints: impl IntoIterator<Item = SocketAddr>) -> Vec<SocketAddr> {
    let mut seen = HashSet::new();
    endpoints
        .into_iter()
        .filter(|endpoint| is_valid_endpoint(*endpoint) && seen.insert(*endpoint))
        .collect()
}

pub(super) async fn connect_endpoint(
    target: SocketAddr,
    source: Option<SocketAddr>,
) -> Result<(UdpSocket, u64), TrackerError> {
    let sock = UdpSocket::bind(direct_bind_addr(target, source)).await?;
    sock.connect(target).await?;
    let conn_id = connect(&Direct(&sock)).await?;
    Ok((sock, conn_id))
}

pub(super) fn direct_bind_addr(target: SocketAddr, source: Option<SocketAddr>) -> SocketAddr {
    let source = source
        .filter(|source| !source.ip().is_unspecified() && source.is_ipv4() == target.is_ipv4());
    match source {
        Some(mut source) => {
            source.set_port(0);
            source
        }
        None if target.is_ipv6() => SocketAddr::from(([0u16; 8], 0)),
        None => SocketAddr::from(([0, 0, 0, 0], 0)),
    }
}
