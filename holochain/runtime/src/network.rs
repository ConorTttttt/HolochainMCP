//! `runtime.network` and `runtime.peers`.

use crate::{Nothing, OPERATION};
use async_trait::async_trait;
use base64::prelude::{Engine, BASE64_URL_SAFE_NO_PAD};
use hctk_conductor_client::Session;
use hctk_ops::{Ctx, Effect, ErrorCode, OpMeta, Operation, ToolError};
use holo_hash::{AgentPubKey, DnaHash};
use holochain_client::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

pub(crate) struct Network(pub(crate) Arc<Session>);

#[derive(Serialize, JsonSchema)]
pub(crate) struct NetworkOut {
    /// The transport in use.
    backend: String,
    /// Where peers can reach this conductor. Empty while it is offline.
    own_urls: Vec<String>,
    connections: Vec<Connection>,
    /// One entry for each DNA of the app.
    dnas: Vec<DnaNetwork>,
}

#[derive(Serialize, JsonSchema)]
struct Connection {
    /// The peer's transport key, which is not its agent key.
    peer: String,
    sent_bytes: u64,
    received_bytes: u64,
    /// Seconds since 1970.
    opened_at_s: u64,
    /// False while the traffic goes through a relay.
    direct: bool,
}

#[derive(Serialize, JsonSchema)]
struct DnaNetwork {
    dna_hash: String,
    /// Estimated number of DHT operations held here.
    held_ops: u64,
    /// Operations that this conductor knows of and is still fetching.
    pending_ops: usize,
    /// Gossip rounds in progress.
    active_rounds: usize,
    /// Peers that this conductor has gossiped with.
    known_peers: usize,
    local_agents: Vec<LocalAgent>,
}

#[derive(Serialize, JsonSchema)]
struct LocalAgent {
    agent: String,
    /// First and last DHT location that it serves. Absent if it serves none.
    #[serde(skip_serializing_if = "Option::is_none")]
    storage_arc: Option<(u32, u32)>,
    /// What `storage_arc` is growing towards.
    #[serde(skip_serializing_if = "Option::is_none")]
    target_arc: Option<(u32, u32)>,
}

#[async_trait]
impl Operation for Network {
    type In = Nothing;
    type Out = NetworkOut;

    fn meta(&self) -> &OpMeta {
        const META: &OpMeta = &OpMeta::new(
            "runtime.network",
            "Show the app's network state: connections, gossip, and how much of each DHT this \
             conductor holds and is still fetching.",
            Effect::ReadNetwork,
            OPERATION,
        );
        META
    }

    async fn run(&self, cx: &Ctx, _: Nothing) -> Result<NetworkOut, ToolError> {
        let (stats, metrics) = self
            .0
            .read(cx, |client| async move {
                Ok((
                    client.network_stats().await?,
                    client.network_metrics().await?,
                ))
            })
            .await?;
        let stats = stats.transport_stats;
        let mut connections: Vec<Connection> = stats
            .connections
            .into_iter()
            .map(|c| Connection {
                peer: c.pub_key,
                sent_bytes: c.send_bytes,
                received_bytes: c.recv_bytes,
                opened_at_s: c.opened_at_s,
                direct: c.is_direct,
            })
            .collect();
        // The conductor keeps no order, and equal states must give equal output.
        connections.sort_by(|a, b| a.peer.cmp(&b.peer));
        let mut dnas: Vec<DnaNetwork> = metrics
            .into_iter()
            .map(|(dna, metrics)| {
                let gossip = metrics.gossip_state_summary;
                let mut local_agents: Vec<LocalAgent> = metrics
                    .local_agents
                    .into_iter()
                    .map(|local| LocalAgent {
                        agent: local.agent.to_string(),
                        storage_arc: arc(&local.storage_arc),
                        target_arc: arc(&local.target_arc),
                    })
                    .collect();
                local_agents.sort_by(|a, b| a.agent.cmp(&b.agent));
                DnaNetwork {
                    dna_hash: dna.to_string(),
                    held_ops: gossip.local_op_count,
                    pending_ops: metrics.fetch_state_summary.pending_requests.len(),
                    active_rounds: gossip.accepted_rounds.len()
                        + usize::from(gossip.initiated_round.is_some()),
                    known_peers: gossip.peer_meta.len(),
                    local_agents,
                }
            })
            .collect();
        dnas.sort_by(|a, b| a.dna_hash.cmp(&b.dna_hash));
        Ok(NetworkOut {
            backend: stats.backend,
            own_urls: stats.peer_urls.iter().map(ToString::to_string).collect(),
            connections,
            dnas,
        })
    }
}

/// An arc is `null` or a pair in every JSON form of it.
fn arc(value: &impl Serialize) -> Option<(u32, u32)> {
    serde_json::from_value(serde_json::to_value(value).ok()?).ok()?
}

pub(crate) struct Peers(pub(crate) Arc<Session>);

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct PeersIn {
    /// Most peers to return
    #[serde(default = "default_limit")]
    #[schemars(range(min = 1, max = 500))]
    limit: usize,
}

fn default_limit() -> usize {
    50
}

#[derive(Serialize, JsonSchema)]
pub(crate) struct PeersOut {
    /// Agents on the app's networks, including its own.
    peers: Vec<Peer>,
    /// How many there are in all. More than `peers` holds if the list was cut.
    total: usize,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, JsonSchema)]
struct Peer {
    dna_hash: String,
    agent: String,
    /// Where it can be reached. Absent if it cannot.
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    signed_at: String,
    expires_at: String,
    /// Whether it said that it was going offline.
    left: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    storage_arc: Option<(u32, u32)>,
}

#[async_trait]
impl Operation for Peers {
    type In = PeersIn;
    type Out = PeersOut;

    fn meta(&self) -> &OpMeta {
        const META: &OpMeta = &OpMeta::new(
            "runtime.peers",
            "List the agents that the conductor knows on the app's networks, where each can be \
             reached and when its record expires.",
            Effect::ReadNetwork,
            OPERATION,
        );
        META
    }

    async fn run(&self, cx: &Ctx, input: PeersIn) -> Result<PeersOut, ToolError> {
        if !(1..=500).contains(&input.limit) {
            return Err(ToolError::invalid_input("`limit` must be from 1 to 500"));
        }
        let records = self
            .0
            .read(cx, |client| async move { client.agent_infos().await })
            .await?;
        let mut peers = records
            .iter()
            .map(|record| {
                peer(record).ok_or_else(|| {
                    ToolError::new(
                        ErrorCode::DecodeError,
                        "the conductor returned an agent record in an unknown form",
                    )
                })
            })
            .collect::<Result<Vec<Peer>, _>>()?;
        peers.sort();
        let total = peers.len();
        peers.truncate(input.limit);
        Ok(PeersOut { peers, total })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SignedRecord {
    /// JSON inside JSON, because the signature covers this exact text.
    agent_info: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    agent: String,
    space: String,
    created_at: String,
    expires_at: String,
    is_tombstone: bool,
    url: Option<String>,
    #[serde(default)]
    storage_arc: Option<(u32, u32)>,
}

fn peer(text: &str) -> Option<Peer> {
    let signed: SignedRecord = serde_json::from_str(text).ok()?;
    let record: Record = serde_json::from_str(&signed.agent_info).ok()?;
    // The network layer drops the first three and the last four bytes of a hash.
    let core = |text: &str| {
        let bytes = BASE64_URL_SAFE_NO_PAD.decode(text).ok()?;
        (bytes.len() == 32).then_some(bytes)
    };
    let time = |micros: &str| Some(Timestamp::from_micros(micros.parse().ok()?).to_string());
    Some(Peer {
        dna_hash: DnaHash::from_raw_32(core(&record.space)?).to_string(),
        agent: AgentPubKey::from_raw_32(core(&record.agent)?).to_string(),
        url: record.url,
        signed_at: time(&record.created_at)?,
        expires_at: time(&record.expires_at)?,
        left: record.is_tombstone,
        storage_arc: record.storage_arc,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn record(agent: &str) -> String {
        let info = json!({
            "agent": agent,
            "space": BASE64_URL_SAFE_NO_PAD.encode([2; 32]),
            "createdAt": "1700000000000000",
            "expiresAt": "1700001200000000",
            "isTombstone": false,
            "url": "https://relay.example:443/key",
            "storageArc": [0, 4294967295u32],
        });
        json!({ "agentInfo": info.to_string(), "signature": "AAAA" }).to_string()
    }

    #[test]
    fn an_agent_record_gets_holochain_hashes_and_times() {
        let peer = peer(&record(&BASE64_URL_SAFE_NO_PAD.encode([1; 32]))).unwrap();
        let agent = AgentPubKey::from_raw_32(vec![1; 32]).to_string();
        assert_eq!(peer.agent, agent);
        assert_eq!(peer.expires_at, "2023-11-14T22:33:20Z");
        assert_eq!(peer.storage_arc, Some((0, u32::MAX)));
    }

    #[test]
    fn an_unknown_record_is_not_guessed_at() {
        assert_eq!(peer(&record("c2hvcnQ")), None);
        assert_eq!(peer("{}"), None);
    }

    #[test]
    fn an_empty_arc_is_absent() {
        assert_eq!(arc(&()), None);
        assert_eq!(arc(&(1, 2)), Some((1, 2)));
    }
}
