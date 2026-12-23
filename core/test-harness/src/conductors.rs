//! Several conductors on one local network, each with a name.

use crate::{LocalNetwork, Sandbox};
use anyhow::{ensure, Context, Result};

/// One conductor for each named agent.
///
/// They start one after another, which `&mut self` enforces. The caller must also install
/// an app in each before it adds the next: two conductors that compile the same zomes at
/// once can take all the memory of a small machine.
#[derive(Debug)]
pub struct Conductors {
    sandboxes: Vec<(String, Sandbox)>,
    // Last, so that the conductors stop first.
    local: LocalNetwork,
}

impl Conductors {
    /// Starts the network that they will share, and no conductor.
    pub async fn new() -> Result<Self> {
        Ok(Self {
            sandboxes: Vec::new(),
            local: LocalNetwork::start().await?,
        })
    }

    /// Starts an empty conductor for `name`, and waits until it answers.
    pub async fn add(&mut self, name: &str) -> Result<&Sandbox> {
        self.vacant(name)?;
        let sandbox = Sandbox::start_empty(&self.local).await;
        self.keep(name, sandbox)
    }

    /// The same, with [`Sandbox::start_standalone`].
    pub async fn add_standalone(&mut self, name: &str) -> Result<&Sandbox> {
        self.vacant(name)?;
        let sandbox = Sandbox::start_standalone(&self.local).await;
        self.keep(name, sandbox)
    }

    fn vacant(&self, name: &str) -> Result<()> {
        ensure!(
            self.sandboxes.iter().all(|(other, _)| other != name),
            "`{name}` already has a conductor"
        );
        Ok(())
    }

    fn keep(&mut self, name: &str, sandbox: Result<Sandbox>) -> Result<&Sandbox> {
        let sandbox = sandbox.with_context(|| format!("the conductor of `{name}`"))?;
        self.sandboxes.push((name.to_owned(), sandbox));
        self.get(name)
    }

    pub fn get(&self, name: &str) -> Result<&Sandbox> {
        let found = self.sandboxes.iter().find(|(other, _)| other == name);
        found
            .map(|(_, sandbox)| sandbox)
            .with_context(|| format!("no conductor for `{name}`"))
    }

    /// Stops one conductor and starts it again, on the same ports and with the same
    /// data. The others keep running.
    pub async fn restart(&mut self, name: &str) -> Result<()> {
        let found = self.sandboxes.iter_mut().find(|(other, _)| other == name);
        let (_, sandbox) = found.with_context(|| format!("no conductor for `{name}`"))?;
        sandbox.restart().await
    }
}
