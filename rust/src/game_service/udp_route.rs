//! Multi-socket UDP route probe protocol and route ranking.
//!
//! Provenance: modeled after OpenWatch `internal/gameroute/gameroute.go`
//! (`OpenWatch Snapshot License 1.0`, commit `45b5c2ce`). Preserves EURYDICE's
//! non-blocking UDP router thread by answering valid 16-byte `OWROUTE1` probes
//! in place before datagrams reach `GameConnections`, and never echoes
//! `OWROUTE2` replies.

use std::time::Duration;

/// Fixed byte length of route probe requests and replies (shorter than link headers).
pub const PROBE_LEN: usize = 16;
/// Seven-byte magic prefix shared by route probe asks and answers.
pub const PROBE_MAGIC: [u8; 7] = *b"OWROUTE";
/// Byte marker for a launcher probe request (`OWROUTE1`).
pub const PROBE_ASK: u8 = b'1';
/// Byte marker for a server probe reply (`OWROUTE2`).
pub const PROBE_ANSWER: u8 = b'2';

const MAGIC_LEN: usize = PROBE_MAGIC.len();

/// Configuration thresholds for ranking candidate UDP routes.
#[derive(Clone, Copy, Debug)]
pub struct RouteConfig {
    /// Maximum acceptable packet loss ratio before a route is penalized behind healthier ones.
    pub max_loss: f64,
    /// Penalty added to score for 100% loss beyond the first dropped probe.
    pub loss_cost: Duration,
    /// Initial probe rounds sent per candidate socket.
    pub rounds: usize,
    /// Additional probe rounds sent by the top finalists.
    pub final_rounds: usize,
    /// Number of finalist sockets promoted to the second measurement pass.
    pub finalists: usize,
    /// Delay between consecutive probes in a round.
    pub spacing: Duration,
    /// Maximum time to wait for trailing probe replies after sending completes.
    pub wait: Duration,
}

impl Default for RouteConfig {
    fn default() -> Self {
        Self {
            max_loss: 0.1,
            loss_cost: Duration::from_millis(500),
            rounds: 16,
            final_rounds: 40,
            finalists: 3,
            spacing: Duration::from_millis(20),
            wait: Duration::from_millis(500),
        }
    }
}

/// Probe round-trip measurements collected for a single candidate UDP socket.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RouteTimes {
    sent: usize,
    answers: Vec<Duration>,
}

impl RouteTimes {
    /// Construct a new measurement summary, sorting `answers` ascending for quantile queries.
    pub fn new(sent: usize, mut answers: Vec<Duration>) -> Self {
        answers.sort_unstable();
        Self { sent, answers }
    }

    /// Number of probes sent on this route.
    pub fn sent(&self) -> usize {
        self.sent
    }

    /// Sorted round-trip samples received on this route.
    pub fn answers(&self) -> &[Duration] {
        &self.answers
    }

    /// Fraction of sent probes that did not return (`1.0` when `sent == 0`).
    pub fn loss(&self) -> f64 {
        if self.sent == 0 {
            return 1.0;
        }
        let answered = self.answers.len().min(self.sent);
        1.0 - (answered as f64 / self.sent as f64)
    }

    fn quantile(&self, q: f64) -> Duration {
        let idx = ((q * self.answers.len() as f64) as usize).min(self.answers.len() - 1);
        self.answers[idx]
    }

    /// Median round-trip time, or [`Duration::ZERO`] when no probe returned.
    pub fn median(&self) -> Duration {
        if self.answers.is_empty() {
            return Duration::ZERO;
        }
        self.quantile(0.5)
    }

    /// 90th-percentile round-trip time, or [`Duration::ZERO`] when no probe returned.
    pub fn p90(&self) -> Duration {
        if self.answers.is_empty() {
            return Duration::ZERO;
        }
        self.quantile(0.9)
    }

    /// Composite route score (lower is better): median RTT + half jitter spread + loss penalty.
    ///
    /// The first dropped probe is free so a single unlucky drop does not sink an otherwise steady
    /// route. Routes with no answers return [`Duration::MAX`].
    pub fn score(&self, config: RouteConfig) -> Duration {
        if self.answers.is_empty() {
            return Duration::MAX;
        }
        let median = self.median();
        let p90 = self.p90();
        let jitter_penalty = p90.saturating_sub(median) / 2;
        let lost = self
            .sent
            .saturating_sub(self.answers.len())
            .saturating_sub(1);
        let loss_penalty = if self.sent > 0 && lost > 0 {
            let ratio = (lost as f64 / self.sent as f64).clamp(0.0, 1.0);
            Duration::from_secs_f64(config.loss_cost.as_secs_f64() * ratio)
        } else {
            Duration::ZERO
        };
        median
            .saturating_add(jitter_penalty)
            .saturating_add(loss_penalty)
    }

    /// Combine two measurement passes for the same route into one sorted summary.
    pub fn merge(&self, other: &Self) -> Self {
        let mut combined = Vec::with_capacity(self.answers.len() + other.answers.len());
        combined.extend_from_slice(&self.answers);
        combined.extend_from_slice(&other.answers);
        Self::new(self.sent.saturating_add(other.sent), combined)
    }
}

/// Returns `true` when `packet` matches the 16-byte `OWROUTE` probe framing (ask or answer).
#[inline]
pub fn is_route_packet(packet: &[u8]) -> bool {
    packet.len() == PROBE_LEN && packet[..MAGIC_LEN] == PROBE_MAGIC
}

/// Returns `true` when `packet` is a 16-byte `OWROUTE1` probe request.
#[inline]
pub fn is_probe_ask(packet: &[u8]) -> bool {
    is_route_packet(packet) && packet[MAGIC_LEN] == PROBE_ASK
}

/// Returns `true` when `packet` is a 16-byte `OWROUTE2` probe reply.
#[inline]
pub fn is_probe_answer(packet: &[u8]) -> bool {
    is_route_packet(packet) && packet[MAGIC_LEN] == PROBE_ANSWER
}

/// Rewrites a valid 16-byte `OWROUTE1` probe into `OWROUTE2` in place without allocating.
///
/// Returns `true` when `packet` was a valid ask and should be echoed back to the sender.
/// Returns `false` for `OWROUTE2` replies or any other datagram so replies are never echoed.
#[inline]
pub fn answer_probe_in_place(packet: &mut [u8]) -> bool {
    if !is_probe_ask(packet) {
        return false;
    }
    packet[MAGIC_LEN] = PROBE_ANSWER;
    true
}

/// Encodes a 16-byte `OWROUTE1` probe request for `measure_id` and probe `index`.
pub fn encode_probe(measure_id: u32, index: u32) -> [u8; PROBE_LEN] {
    let mut packet = [0u8; PROBE_LEN];
    packet[..MAGIC_LEN].copy_from_slice(&PROBE_MAGIC);
    packet[MAGIC_LEN] = PROBE_ASK;
    packet[8..12].copy_from_slice(&measure_id.to_be_bytes());
    packet[12..16].copy_from_slice(&index.to_be_bytes());
    packet
}

/// Extracts `(measure_id, index)` from a 16-byte `OWROUTE1` or `OWROUTE2` packet.
pub fn decode_probe_ids(packet: &[u8]) -> Option<(u32, u32)> {
    if !is_route_packet(packet) {
        return None;
    }
    let measure_id = u32::from_be_bytes([packet[8], packet[9], packet[10], packet[11]]);
    let index = u32::from_be_bytes([packet[12], packet[13], packet[14], packet[15]]);
    Some((measure_id, index))
}

/// Orders indices of answered routes best first: routes within `config.max_loss` precede lossy
/// routes, and ties within each group are ordered by ascending [`RouteTimes::score`].
pub fn rank_routes(times: &[RouteTimes], config: RouteConfig) -> Vec<usize> {
    let mut order: Vec<usize> = times
        .iter()
        .enumerate()
        .filter(|(_, sample)| !sample.answers().is_empty())
        .map(|(idx, _)| idx)
        .collect();
    order.sort_by_key(|&idx| {
        let sample = &times[idx];
        let loss_bit = u8::from(sample.loss() > config.max_loss);
        (loss_bit, sample.score(config))
    });
    order
}

/// Returns up to `keep` best route indices, ranked best first.
pub fn choose_routes(times: &[RouteTimes], config: RouteConfig, keep: usize) -> Vec<usize> {
    let mut ranked = rank_routes(times, config);
    ranked.truncate(keep);
    ranked
}

/// Returns the index of the best answered route, or `None` if no route returned any probe.
pub fn choose_route(times: &[RouteTimes], config: RouteConfig) -> Option<usize> {
    rank_routes(times, config).into_iter().next()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(v: u64) -> Duration {
        Duration::from_millis(v)
    }

    #[test]
    fn valid_probe_ask_answers_in_place_and_reply_is_never_echoed() {
        let mut ask = encode_probe(0x0102_0304, 7);
        assert_eq!(&ask[..8], b"OWROUTE1");
        assert!(is_route_packet(&ask));
        assert!(is_probe_ask(&ask));
        assert!(!is_probe_answer(&ask));
        assert_eq!(decode_probe_ids(&ask), Some((0x0102_0304, 7)));

        assert!(answer_probe_in_place(&mut ask));
        assert_eq!(&ask[..8], b"OWROUTE2");
        assert!(is_route_packet(&ask));
        assert!(!is_probe_ask(&ask));
        assert!(is_probe_answer(&ask));
        assert_eq!(decode_probe_ids(&ask), Some((0x0102_0304, 7)));

        let before = ask;
        assert!(!answer_probe_in_place(&mut ask));
        assert_eq!(ask, before);
    }

    #[test]
    fn malformed_or_wrong_length_packets_are_ignored() {
        let mut short = *b"OWROUTE1";
        assert!(!is_route_packet(&short));
        assert!(!answer_probe_in_place(&mut short));

        let mut long = [0u8; PROBE_LEN + 1];
        long[..8].copy_from_slice(b"OWROUTE1");
        assert!(!is_route_packet(&long));
        assert!(!answer_probe_in_place(&mut long));

        let mut wrong_tag = encode_probe(1, 2);
        wrong_tag[7] = b'3';
        assert!(is_route_packet(&wrong_tag));
        assert!(!is_probe_ask(&wrong_tag));
        assert!(!is_probe_answer(&wrong_tag));
        assert!(!answer_probe_in_place(&mut wrong_tag));
        assert_eq!(wrong_tag[7], b'3');
    }

    #[test]
    fn choose_route_prefers_steady_low_loss_over_faster_lossy_path() {
        let config = RouteConfig::default();
        let fast_lossy = RouteTimes::new(20, vec![ms(12); 15]); // 25% loss (> 10%), 12ms RTT
        let steady_low_loss = RouteTimes::new(20, vec![ms(35); 19]); // 5% loss (<= 10%), 35ms RTT
        let unanswered = RouteTimes::new(20, Vec::new());

        let ranked = rank_routes(&[fast_lossy, unanswered, steady_low_loss], config);
        assert_eq!(ranked, vec![2, 0]);
        assert_eq!(
            choose_route(
                &[
                    RouteTimes::new(20, vec![ms(12); 15]),
                    RouteTimes::new(20, Vec::new()),
                    RouteTimes::new(20, vec![ms(35); 19]),
                ],
                config
            ),
            Some(2)
        );
    }

    #[test]
    fn choose_route_prefers_lower_jitter_and_handles_all_unanswered() {
        let config = RouteConfig::default();
        let jittery = RouteTimes::new(10, vec![ms(20), ms(30), ms(30), ms(30), ms(30), ms(90)]);
        let steady = RouteTimes::new(10, vec![ms(30); 6]);
        assert!(steady.score(config) < jittery.score(config));
        assert_eq!(choose_route(&[jittery, steady], config), Some(1));

        assert_eq!(
            choose_route(&[RouteTimes::new(16, Vec::new())], config),
            None
        );
        assert_eq!(
            choose_routes(&[RouteTimes::new(0, Vec::new())], config, 2),
            Vec::<usize>::new()
        );
    }
}
