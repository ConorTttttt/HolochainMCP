//! What people do on a Unyt network, one method for each step. Each waits until this
//! agent's conductor can see what the step answers.

use crate::{until, UnytAgent};
use anyhow::Result;
use hctk_unyt_types::engine::entries::{
    AcceptInput, CommitmentInput, CommitmentToProposalInput, CounterProposalInput,
    CreateParkedSpendInput, ProposalInput, RAVEExecuteInputs, ReceiptInput, ReclaimInput,
    RejectInput,
};
use hctk_unyt_types::engine::{GlobalDefinitionExt, Transaction, UnitMap, RAVE};
use holo_hash::{ActionHash, ActionHashB64};
use holochain_zome_types::prelude::GetStrategy;
use serde_json::Value;

/// A published agreement, and the template that it runs.
#[derive(Clone, Debug)]
pub struct Agreement {
    pub template: ActionHashB64,
    pub id: ActionHashB64,
}

/// Amounts by unit index. Negative is given.
pub fn amount(units: &[(u32, &str)]) -> UnitMap {
    UnitMap::from(units.to_vec())
}

impl UnytAgent {
    pub async fn propose(
        &self,
        to: &UnytAgent,
        amount: UnitMap,
        lane: &ActionHash,
    ) -> Result<ActionHashB64> {
        let input = ProposalInput {
            counterparty: to.key.clone().into(),
            amount,
            note: None,
            lane_definitions: vec![lane.clone()],
        };
        self.call("create_proposal", input).await
    }

    /// Answers a proposal with another.
    pub async fn counter(
        &self,
        proposal: &ActionHashB64,
        amount: UnitMap,
    ) -> Result<ActionHashB64> {
        until("the proposal can be countered", || {
            let input = CounterProposalInput {
                previous_proposal: proposal.clone(),
                amount: amount.clone(),
                note: None,
            };
            self.call("create_counter_proposal", input)
        })
        .await
    }

    /// Commits to the terms of a proposal.
    pub async fn commit_to(&self, proposal: &ActionHashB64) -> Result<ActionHashB64> {
        until("the proposal can be committed to", || {
            let input = CommitmentToProposalInput {
                proposal: proposal.clone(),
                note: None,
            };
            self.call("create_commit_to_proposal", input)
        })
        .await
    }

    /// Commits without a proposal.
    pub async fn commit(
        &self,
        to: &UnytAgent,
        amount: UnitMap,
        note: &str,
        lane: &ActionHash,
    ) -> Result<ActionHashB64> {
        let input = CommitmentInput {
            counterparty: to.key.clone().into(),
            amount,
            note: Some(note.to_owned()),
            lane_definitions: vec![lane.clone()],
        };
        self.call("create_commitment", input).await
    }

    pub async fn accept(&self, commitment: &ActionHashB64) -> Result<ActionHashB64> {
        until("the commitment can be accepted", || {
            let input = AcceptInput {
                commitment: commitment.clone(),
                note: None,
            };
            self.call("create_accept", input)
        })
        .await
    }

    pub async fn receipt(&self, accept: &ActionHashB64) -> Result<ActionHashB64> {
        until("the accept can be receipted", || {
            let input = ReceiptInput {
                hash: accept.clone(),
                note: None,
            };
            self.call("create_receipt_for_accept", input)
        })
        .await
    }

    /// Rejects a proposal or a commitment.
    pub async fn reject(&self, offer: &ActionHashB64) -> Result<ActionHashB64> {
        until("the offer can be rejected", || {
            let input = RejectInput {
                proposal: offer.clone(),
                note: None,
            };
            self.call("create_reject_proposal", input)
        })
        .await
    }

    /// Takes back what a rejected offer had set aside.
    pub async fn reclaim(&self, rejection: &ActionHashB64) -> Result<ActionHashB64> {
        until("the rejection can be reclaimed", || {
            let input = ReclaimInput {
                rejection: rejection.clone(),
                note: None,
            };
            self.call("create_reclaim_balance", input)
        })
        .await
    }

    /// Parks a spend for an agreement, for `executor` to run.
    pub async fn park_spend(
        &self,
        agreement: &ActionHashB64,
        executor: &UnytAgent,
        role: &str,
        amount: UnitMap,
        payload: Value,
    ) -> Result<ActionHashB64> {
        until("the agreement can be paid", || {
            let input = CreateParkedSpendInput {
                ea_id: agreement.clone().into(),
                executor: Some(executor.key.clone()),
                ct_role_id: Some(role.to_owned()),
                amount: amount.clone(),
                spender_payload: payload.clone(),
                lane_definitions: Vec::new(),
            };
            self.call("create_parked_spend", input)
        })
        .await
    }

    /// Runs an agreement once, with everything that is parked for it. An error from Unyt is
    /// returned as it is. The one that is tried again is Holochain's, for a commit that did
    /// not happen because the DHT has yet to hold something that it refers to.
    pub async fn execute(
        &self,
        agreement: &ActionHashB64,
        inputs: Value,
    ) -> Result<(RAVE, ActionHashB64)> {
        let global: GlobalDefinitionExt = self.call("get_current_global_definition", ()).await?;
        let global: ActionHash = global.id.into();
        let ran = until("the DHT holds what the run refers to", || async {
            let input = RAVEExecuteInputs {
                executor_inputs: inputs.clone(),
                ea_id: agreement.clone().into(),
                links: Vec::new(),
                global_definition: global.clone(),
                lane_definitions: Vec::new(),
                strategy: GetStrategy::default(),
            };
            match self.call("execute_rave", input).await {
                Err(error) if format!("{error:#}").contains("DepMissingFromDht") => Err(error),
                ran => Ok(ran),
            }
        });
        let (rave, id): (RAVE, ActionHash) = ran.await??;
        Ok((rave, id.into()))
    }

    /// What is parked for this agent to run, by transaction.
    pub async fn parked_for(&self, agreement: &ActionHashB64) -> Result<Vec<ActionHashB64>> {
        let id: ActionHash = agreement.clone().into();
        let parked: Vec<Transaction> = self.call("get_parked_links_by_ea", id).await?;
        Ok(parked.into_iter().map(|tx| tx.id).collect())
    }

    /// Takes what a run of an agreement allocated to this agent.
    pub async fn collect(&self, run: &ActionHashB64) -> Result<ActionHashB64> {
        until("the run can be collected", || {
            let input = ReceiptInput {
                hash: run.clone(),
                note: None,
            };
            self.call("create_receipt_from_rave", input)
        })
        .await
    }
}
