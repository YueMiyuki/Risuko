use std::net::IpAddr;
use std::time::{Duration, Instant};

use super::{Network, Voter, MIN_VOTER_NETWORKS};

pub(super) const MAX_CANDIDATES: usize = 32;
pub(super) const MAX_VOTER_NETWORKS: usize = 64;
const MAX_GATEWAYS: usize = 8;
pub(super) const GATEWAY_TTL: Duration = Duration::from_secs(3 * 60 * 60);

#[derive(Debug)]
pub(super) struct Candidate {
    pub(super) addr: IpAddr,
    pub(super) networks: Vec<Network>,
    touched: u64,
}

#[derive(Debug)]
struct Gateway {
    id: Voter,
    addr: IpAddr,
    backed: Option<Instant>,
}

#[derive(Debug, Default)]
pub(super) struct Family {
    pub(super) elected: Option<IpAddr>,
    gateways: Vec<Gateway>,
    pub(super) candidates: Vec<Candidate>,
    clock: u64,
}

impl Family {
    fn backed(&self, addr: IpAddr) -> bool {
        self.gateways
            .iter()
            .any(|gateway| gateway.addr == addr && gateway.backed.is_some())
    }

    fn strength(&self, addr: IpAddr) -> usize {
        let networks = self
            .candidates
            .iter()
            .find(|candidate| candidate.addr == addr)
            .map_or(0, |candidate| candidate.networks.len());
        if self.backed(addr) {
            networks.max(MIN_VOTER_NETWORKS)
        } else {
            networks
        }
    }

    fn protected(&self, addr: IpAddr) -> bool {
        self.elected == Some(addr) || self.backed(addr)
    }

    pub(super) fn cast(&mut self, addr: IpAddr, network: Network) -> bool {
        self.clock += 1;
        if let Some(candidate) = self
            .candidates
            .iter_mut()
            .find(|candidate| candidate.addr == addr && candidate.networks.contains(&network))
        {
            candidate.touched = self.clock;
            return false;
        }
        for candidate in &mut self.candidates {
            if candidate.addr != addr {
                candidate.networks.retain(|voted| *voted != network);
            }
        }
        self.candidates
            .retain(|candidate| candidate.addr == addr || !candidate.networks.is_empty());
        let index = match self
            .candidates
            .iter()
            .position(|candidate| candidate.addr == addr)
        {
            Some(index) => index,
            None => {
                if self.candidates.len() >= MAX_CANDIDATES && !self.evict_for_newcomer() {
                    return true;
                }
                self.candidates.push(Candidate {
                    addr,
                    networks: Vec::new(),
                    touched: self.clock,
                });
                self.candidates.len() - 1
            }
        };
        let candidate = &mut self.candidates[index];
        candidate.touched = self.clock;
        if candidate.networks.len() >= MAX_VOTER_NETWORKS {
            candidate.networks.remove(0);
        }
        candidate.networks.push(network);
        true
    }

    fn evict_for_newcomer(&mut self) -> bool {
        let victim = self
            .candidates
            .iter()
            .enumerate()
            .min_by_key(|(_, candidate)| {
                (
                    self.protected(candidate.addr),
                    candidate.networks.len(),
                    candidate.touched,
                )
            })
            .map(|(index, _)| index);
        match victim {
            Some(index)
                if !self.protected(self.candidates[index].addr)
                    && self.candidates[index].networks.len() <= 1 =>
            {
                self.candidates.swap_remove(index);
                true
            }
            _ => false,
        }
    }

    pub(super) fn report_gateway(&mut self, addr: IpAddr, id: Voter, now: Instant) {
        let previous = match self.gateways.iter_mut().find(|gateway| gateway.id == id) {
            Some(gateway) => {
                gateway.backed = Some(now);
                Some(std::mem::replace(&mut gateway.addr, addr))
            }
            None => {
                if self.gateways.len() >= MAX_GATEWAYS {
                    self.gateways.remove(0);
                }
                self.gateways.push(Gateway {
                    id,
                    addr,
                    backed: Some(now),
                });
                None
            }
        };
        if previous == Some(addr) {
            return;
        }
        if let Some(stale) = previous {
            self.candidates.retain(|candidate| candidate.addr != stale);
        }
        let wins = self
            .elected
            .is_none_or(|current| current == addr || self.strength(addr) >= self.strength(current));
        if wins {
            self.elected = Some(addr);
        }
    }

    pub(super) fn reelect(&mut self) {
        let mut best: Option<(IpAddr, usize)> = None;
        for addr in self
            .candidates
            .iter()
            .map(|candidate| candidate.addr)
            .chain(self.gateways.iter().map(|gateway| gateway.addr))
        {
            let strength = self.strength(addr);
            if strength < MIN_VOTER_NETWORKS {
                continue;
            }
            if best.is_none_or(|(_, top)| strength > top) {
                best = Some((addr, strength));
            }
        }
        let Some((addr, strength)) = best else {
            return;
        };
        match self.elected {
            Some(current) if current == addr || strength <= self.strength(current) => {}
            _ => self.elected = Some(addr),
        }
    }

    pub(super) fn halve(&mut self, now: Instant) {
        for candidate in &mut self.candidates {
            let keep = candidate.networks.len() / 2;
            let drop = candidate.networks.len() - keep;
            candidate.networks.drain(..drop);
        }
        self.candidates
            .retain(|candidate| !candidate.networks.is_empty());
        for gateway in &mut self.gateways {
            if gateway
                .backed
                .is_some_and(|at| now.saturating_duration_since(at) >= GATEWAY_TTL)
            {
                gateway.backed = None;
            }
        }
    }
}
