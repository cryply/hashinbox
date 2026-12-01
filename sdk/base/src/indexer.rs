//! [`Indexer`]: one network's chain into its [`BlockStore`], a step at a
//! time, moving every kind of index ([`Indexes`]) over it.

use std::{
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use tracing::Instrument as _;

use crate::{
    Balances, BlockHeader, BlockStore, Chained, Confirmer, Kept, Network, Networked, NotServed,
    Skipped, TransactionIndexStore, TransactionIndexer, WalletIndexStore, WalletIndexer,
};

/// Blocks fetched per step unless [`Indexer::with_batch`] says otherwise.
pub const DEFAULT_BATCH: u64 = 100;

/// What one [`Indexer::next`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Next {
    /// Kept blocks through this one.
    Indexed(BlockHeader),
    /// Reorged kept blocks from this position: the chain took them back.
    Reorged(u64),
    /// Nothing to fetch.
    Idle,
}

/// What an [`Indexer`] did since it was made: how healthy it is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Blocks kept.
    pub blocks: u64,
    /// The last block kept.
    pub last: Option<BlockHeader>,
    /// The chain's newest block at the last step; with `last`, the lag.
    pub tip: Option<u64>,
    /// The confirmed position at the last step: `confirmations` below
    /// `tip` ([`crate::Tips::confirmed`]).
    pub confirmed: Option<u64>,
    /// The chain's line ([`Chained::line`]) at the last step: nothing below
    /// it is read.
    pub line: Option<u64>,
    /// Kept blocks reorged because the chain took them back.
    pub reorgs: u64,
    /// Failed steps, and failed closes ([`Indexes::close`]).
    pub failures: u64,
    /// The last failure, cleared by the next kept block of a step whose
    /// closes all succeeded.
    pub error: Option<String>,
}

impl Stats {
    /// Counts `error` in `failures`; it is the last `error`.
    fn fail(&mut self, error: &error::Error) {
        self.failures += 1;
        self.error = Some(format!("{error:#}"));
    }
}

/// [`Stats`] as they change, behind their own lock.
#[derive(Default)]
struct StatsWithMutex(Mutex<Stats>);

impl StatsWithMutex {
    fn get(&self) -> std::sync::MutexGuard<'_, Stats> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One kind of index over a network's blocks: a part of its [`Indexer`].
/// Keeping blocks moves its items ([`BlockStore::insert`]); the part says
/// where they need reading and closes their gaps.
#[async_trait::async_trait]
pub trait Indexes: Send + Sync {
    /// The lowest next block of its indexing items, at or above `from` and
    /// at or below `through` (`None`: no bound): where the next run may
    /// start.
    ///
    /// # Errors
    ///
    /// When its store cannot read.
    async fn next(&self, from: u64, through: Option<u64>) -> error::Result<Option<u64>>;

    /// Closes the gaps of its items whose next block is below `line`, the
    /// chain's, `confirmed` its confirmed position ([`crate::Tips::confirmed`]).
    ///
    /// # Errors
    ///
    /// When the chain or its store fails; the step goes on.
    async fn close(&self, line: u64, confirmed: u64) -> error::Result<()>;

    /// Moves its items stuck below `below`, behind a block the node no
    /// longer serves: an unstarted one starts at `start`, a started one is
    /// [`crate::IndexState::NoData`].
    ///
    /// # Errors
    ///
    /// When its store fails.
    async fn skip(&self, below: u64, start: u64) -> error::Result<Skipped>;
}

/// Indexes one network: fetches blocks up to the produced tip and keeps them,
/// deleting kept blocks the chain took back, and has each of its
/// parts close the gaps of its items below the chain's line. The caller
/// steps it ([`Indexer::next`]), about every [`Indexer::interval`]. Each
/// step is logged as `index.step` (`start end blocks ms outcome calls rpc_ms
/// wait_ms transactions matched legs lag`), debug; each reorg as
/// `index.reorg` (`position`), info; the caller's span names the network.
/// Its node calls run in spans that say why: `index.tips`,
/// `index.fetch{start,end}`, `index.check{position}`.
pub struct Indexer {
    chain: Arc<dyn Chained>,
    /// Keeping blocks advances the items of every part, in the same write
    /// as the blocks; deleting them rewinds every part.
    blocks: Arc<dyn BlockStore>,
    parts: Vec<Arc<dyn Indexes>>,
    interval: Duration,
    batch: u64,
    stats: StatsWithMutex,
}

impl Indexer {
    /// Indexes `chain` into `blocks`, for the items of `parts`, stepped
    /// about every `interval` once at the tip.
    #[must_use]
    pub fn new(
        chain: Arc<dyn Chained>,
        blocks: Arc<dyn BlockStore>,
        parts: Vec<Arc<dyn Indexes>>,
        interval: Duration,
    ) -> Self {
        Self {
            chain,
            blocks,
            parts,
            interval,
            batch: DEFAULT_BATCH,
            stats: StatsWithMutex::default(),
        }
    }

    /// Over `chain`, both kinds of index: wallet indexes in `indexes`,
    /// settled with `balances` (`None`: they jump), and transaction indexes
    /// in `transactions`, settled with `confirmer` (`None`: they are given
    /// up).
    #[must_use]
    pub fn both(
        chain: Arc<dyn Chained>,
        blocks: Arc<dyn BlockStore>,
        indexes: Arc<dyn WalletIndexStore>,
        transactions: Arc<dyn TransactionIndexStore>,
        balances: Option<Arc<dyn Balances>>,
        confirmer: Option<Arc<dyn Confirmer>>,
        interval: Duration,
    ) -> Self {
        let wallets = WalletIndexer::new(indexes, Arc::clone(&chain), balances);
        let transactions = TransactionIndexer::new(transactions, Arc::clone(&chain), confirmer);
        Self::new(
            chain,
            blocks,
            vec![Arc::new(wallets), Arc::new(transactions)],
            interval,
        )
    }

    /// How long to wait between steps once at the tip.
    #[must_use]
    pub const fn interval(&self) -> Duration {
        self.interval
    }

    /// The chain it reads: what a target becomes an index with.
    #[must_use]
    pub fn chain(&self) -> Arc<dyn Chained> {
        self.chain.clone()
    }

    /// Fetches at most `batch` positions per step (at least one).
    #[must_use]
    pub fn with_batch(mut self, batch: u64) -> Self {
        self.batch = batch.max(1);
        self
    }

    /// What it did so far.
    #[must_use]
    pub fn stats(&self) -> Stats {
        self.stats.get().clone()
    }

    /// One step of at most a batch: from the furthest-behind indexing item
    /// of any part, or else from the last kept block. When the chain no
    /// longer has the last kept block, deletes it (a reorg); the next step
    /// checks the one below. Never below the chain's line
    /// ([`Chained::line`]): each part first closes the gaps of its items
    /// below it ([`Indexes::close`]; a failure is counted, never failing the
    /// step). When the node no longer serves a block (pruned history), an
    /// item that has not started starts at the first block it serves; one
    /// that has started becomes [`crate::IndexState::NoData`] and the step
    /// fails.
    ///
    /// # Errors
    ///
    /// When the chain or a store fails, the chain changes mid-fetch
    /// (retry), or the node no longer serves a block a started item or the
    /// network needs ([`NotServed`]); counted in [`Stats::failures`].
    pub async fn next(&self) -> error::Result<Next> {
        let (started, kept) = (Instant::now(), self.stats.get().blocks);
        let mut fetched = Fetched::default();
        let (next, tally) = rpc::Tally::of(self.step(&mut fetched)).await;
        if let Err(error) = &next {
            self.stats.get().fail(error);
        }
        let shown = |position: Option<u64>| position.map_or("-".to_owned(), |p| p.to_string());
        let range = fetched.range;
        let (start, end) = (shown(range.map(|r| r.0)), shown(range.map(|r| r.1)));
        let stats = self.stats.get().clone();
        let blocks = stats.blocks - kept;
        let lag = shown(
            stats
                .tip
                .zip(stats.last)
                .map(|(tip, last)| tip.saturating_sub(last.position)),
        );
        let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let outcome = match &next {
            Ok(Next::Indexed(_)) => "indexed",
            Ok(Next::Reorged(_)) => "reorged",
            Ok(Next::Idle) => "idle",
            Err(_) => "failed",
        };
        let (calls, rpc_ms, wait_ms) = (tally.calls, tally.rpc_ms, tally.wait_ms);
        let (transactions, matched, legs) = (
            fetched.transactions,
            fetched.kept.matched,
            fetched.kept.legs,
        );
        tracing::debug!(
            target: crate::events::INDEX_STEP,
            start, end, blocks, ms, outcome, calls, rpc_ms, wait_ms, transactions, matched, legs, lag
        );
        next
    }

    /// [`Self::fetch`]; when the node no longer serves a block an item
    /// needs, [`Self::skip`] and, when every such item moved, fetch again.
    async fn step(&self, fetched: &mut Fetched) -> error::Result<Next> {
        match self.fetch(fetched).await {
            Err(error) => error::on!(error, {
                NotServed as gap if self.skip(*gap).await? => self.fetch(fetched).await,
                _ => Err(error),
            }),
            next => next,
        }
    }

    /// Moves the items stuck behind `gap`, a block the node no longer
    /// serves, out of the way. When one needs it (or the block after it),
    /// finds the first block the node serves; below it nothing is served.
    /// Every item whose next block is below that and has not started starts
    /// there; every one that has started becomes
    /// [`crate::IndexState::NoData`] ([`Indexes::skip`]). Whether the step
    /// can go on: one moved, and none had started.
    ///
    /// # Errors
    ///
    /// When the chain or a store fails.
    async fn skip(&self, gap: NotServed) -> error::Result<bool> {
        let mut needs = false;
        for part in &self.parts {
            needs |= part
                .next(0, Some(gap.position.saturating_add(1)))
                .await?
                .is_some();
        }
        if !needs {
            return Ok(false);
        }
        let tips = self
            .chain
            .tips()
            .instrument(tracing::info_span!("index.tips"));
        let tip = tips.await?.position;
        let start = first_served(&*self.chain, gap.position, tip).await?;
        let mut skipped = Skipped::default();
        for part in &self.parts {
            skipped = skipped.and(part.skip(start, start).await?);
        }
        Ok(skipped.moved && !skipped.stopped)
    }

    async fn fetch(&self, fetched: &mut Fetched) -> error::Result<Next> {
        let network = self.network();
        let last = self.blocks.find_last(network).await?;
        // The tip first: a network with nothing to index still shows it.
        let tips = self
            .chain
            .tips()
            .instrument(tracing::info_span!("index.tips"));
        let tips = tips.await?;
        let tip = tips.position;
        let confirmations = self.chain.confirmations();
        let confirmed = tips.confirmed(confirmations);
        let line = self.chain.line().at(tips, confirmations);
        {
            let mut stats = self.stats.get();
            stats.tip = Some(tip);
            stats.confirmed = Some(confirmed);
            stats.line = Some(line);
        }
        if let Some(reorged) = self.check(line, last.as_ref()).await? {
            return Ok(reorged);
        }
        let mut closed = true;
        for part in &self.parts {
            if let Err(error) = part.close(line, confirmed).await {
                self.stats.get().fail(&error);
                closed = false;
            }
        }
        // After the closes: no item left to read is below the line.
        let through = last.as_ref().map(|last| last.position);
        let mut lagging = None;
        for part in &self.parts {
            lagging = lagging
                .into_iter()
                .chain(part.next(line, through).await?)
                .min();
        }
        // Forward starts at the last kept block, to see it is still on the chain.
        let Some(start) = lagging.or(through) else {
            return Ok(Next::Idle);
        };
        let start = start.max(line);
        let end = tip.min(start.saturating_add(self.batch - 1));
        fetched.range = Some((start, end));
        let span = tracing::info_span!("index.fetch", start, end);
        let run = self.chain.blocks(start, end).instrument(span).await?;
        fetched.transactions = run
            .iter()
            .map(|block| block.transactions.0.len() as u64)
            .sum();
        // The run may end early (the node has no more yet): only the
        // positions it reached can tell whether the last kept block is gone.
        let Some(reached) = run.last().map(|header| header.position) else {
            return Ok(Next::Idle);
        };

        // One below the start is the line's to check (`Self::check`).
        if let Some(last) = &last
            && (start..=reached).contains(&last.position)
            && !run.contains(last)
        {
            return self.reorg(last).await;
        }
        let Some(header) = run.last().cloned() else {
            return Ok(Next::Idle);
        };
        if lagging.is_none() && last.as_ref() == Some(&header) {
            return Ok(Next::Idle);
        }
        fetched.kept = self.blocks.insert(&run).await?;
        let mut stats = self.stats.get();
        stats.blocks += run.len() as u64;
        stats.last = Some(header.clone());
        if closed {
            stats.error = None;
        }
        drop(stats);
        Ok(Next::Indexed(header))
    }

    /// When `last`, the last kept block, is below `line`, checks the chain
    /// still has it: when not, deletes it instead (the next step
    /// checks the one below). With it, every leg kept below is final
    /// history. A node that no longer serves it ([`NotServed`], pruned
    /// history) counts as having it: it is far below the final tip.
    async fn check(&self, line: u64, last: Option<&BlockHeader>) -> error::Result<Option<Next>> {
        let Some(last) = last.filter(|last| last.position < line) else {
            return Ok(None);
        };
        let span = tracing::info_span!("index.check", position = last.position);
        let gone = match self.chain.block(last.position).instrument(span).await {
            Ok(block) => block.is_none_or(|block| block.header != *last),
            Err(error) => error::on!(error, {
                NotServed as _ => false,
                _ => return Err(error),
            }),
        };
        if !gone {
            return Ok(None);
        }
        self.reorg(last).await.map(Some)
    }

    /// Deletes `last`, the last kept block, and above: the chain took it
    /// back.
    async fn reorg(&self, last: &BlockHeader) -> error::Result<Next> {
        self.blocks.delete(self.network(), last.position).await?;
        self.stats.get().reorgs += 1;
        tracing::info!(target: crate::events::INDEX_REORG, position = last.position);
        Ok(Next::Reorged(last.position))
    }
}

/// The first position in `from..=tip` whose block the node serves, the
/// block at `from` not served. Pruning removes a prefix of history, so
/// "served" flips once: a binary search of about `log2(tip - from)` full
/// block reads.
///
/// # Errors
///
/// [`NotServed`] when not even the tip is served; a failed read.
async fn first_served(chain: &dyn Chained, from: u64, tip: u64) -> error::Result<u64> {
    error::ensure!(
        tip > from && served(chain, tip).await?,
        NotServed { position: tip }
    );
    // The block at `low` is not served; the one at `high` is.
    let (mut low, mut high) = (from, tip);
    while high - low > 1 {
        let middle = low + (high - low) / 2;
        if served(chain, middle).await? {
            high = middle;
        } else {
            low = middle;
        }
    }
    Ok(high)
}

/// Whether the node serves the block at `position` (a skipped one counts).
async fn served(chain: &dyn Chained, position: u64) -> error::Result<bool> {
    let span = tracing::info_span!("index.check", position);
    match chain.block(position).instrument(span).await {
        Ok(_) => Ok(true),
        Err(error) => error::on!(error, {
            NotServed as _ => Ok(false),
            _ => Err(error),
        }),
    }
}

/// What one step fetched and kept, for its `index.step` event.
#[derive(Default)]
struct Fetched {
    /// The positions last asked for.
    range: Option<(u64, u64)>,
    /// The transactions of the blocks last fetched.
    transactions: u64,
    /// What keeping them kept for the indexes.
    kept: Kept,
}

impl Networked for Indexer {
    fn network(&self) -> &Network {
        self.chain.network()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Address, Asset, Birthday, Chain, IndexState, WalletIndex, WalletIndexStore,
        WalletIndexTarget,
        testing::{
            Memory, Served,
            fixtures::{header, quiet},
            idle, indexer as real,
        },
    };

    const TIP: u64 = 50;

    /// A chain with a block at every position `0..=TIP`, serving those from
    /// `first`; the stores in memory; an indexer over both fetching `batch`
    /// a step.
    fn indexer(first: u64, batch: u64) -> (Served, Arc<Memory>, Indexer) {
        let network = Network::new(Chain::from_static("test"), "fake");
        let chain = Served::new(quiet(&network, TIP), 0);
        chain.prune(first);
        let memory = Arc::new(Memory::new());
        let indexer = real(chain.clone(), memory.clone(), None, None).with_batch(batch);
        (chain, memory, indexer)
    }

    /// Watches the native asset of `address` from `from`.
    async fn watch(chain: &Served, memory: &Memory, address: &str, from: u64) {
        let network = chain.network().clone();
        let asset = Asset::native(network.clone());
        let address = Address::new(network, address);
        let target = WalletIndexTarget::new(Arc::new(chain.clone()), address, asset)
            .with_birthday(Birthday::At(from));
        WalletIndexStore::insert(memory, &target).await.unwrap();
    }

    const fn at(index: &WalletIndex) -> Option<u64> {
        index.progress.indexed_at
    }

    #[tokio::test]
    async fn a_network_with_nothing_to_index_still_reads_its_tip() {
        let (_chain, _memory, indexer) = indexer(0, 100);
        assert_eq!(indexer.next().await.unwrap(), Next::Idle);
        let stats = indexer.stats();
        assert_eq!((stats.tip, stats.confirmed), (Some(TIP), Some(TIP)));
    }

    #[tokio::test]
    async fn an_unstarted_index_starts_at_the_first_served_block() {
        let (chain, memory, indexer) = indexer(20, 100);
        watch(&chain, &memory, "a", 5).await;
        assert_eq!(indexer.next().await.unwrap(), Next::Indexed(header(TIP, 0)));
        let index = memory.wallet_index("a");
        assert_eq!((index.requested_from, index.birthday), (5, 20));
        assert_eq!(
            (index.progress.state, at(&index)),
            (IndexState::Indexing, Some(TIP))
        );
    }

    #[tokio::test]
    async fn a_started_index_with_a_gap_has_no_data_and_fails_the_step() {
        let (chain, memory, indexer) = indexer(0, 10);
        watch(&chain, &memory, "a", 0).await;
        indexer.next().await.unwrap();
        assert_eq!(at(&memory.wallet_index("a")), Some(9));
        // A fresh index behind it, and the node prunes past both.
        watch(&chain, &memory, "b", 3).await;
        chain.prune(30);
        let error = indexer.next().await.unwrap_err();
        assert_eq!(
            error.find::<NotServed>().copied(),
            Some(NotServed { position: 3 })
        );
        let (a, b) = (memory.wallet_index("a"), memory.wallet_index("b"));
        assert_eq!(a.progress.state, IndexState::NoData);
        assert_eq!(
            a.progress.reason.as_deref(),
            Some("node no longer serves block 10")
        );
        assert_eq!(at(&a), Some(9));
        assert_eq!(
            (b.progress.state, b.birthday, b.requested_from),
            (IndexState::Indexing, 30, 3)
        );
        assert!(indexer.stats().error.is_some());
    }

    #[tokio::test]
    async fn a_paused_index_is_skipped_and_resumes_without_a_gap() {
        let (chain, memory, indexer) = indexer(0, 10);
        watch(&chain, &memory, "a", 0).await;
        watch(&chain, &memory, "b", 0).await;
        indexer.next().await.unwrap();
        let b = memory.wallet_index("b");
        assert_eq!(at(&b), Some(9));
        let set = |state| WalletIndexStore::set_state(&*memory, &b, state, None);
        set(IndexState::Paused).await.unwrap();
        idle(&indexer).await;
        assert_eq!(at(&memory.wallet_index("a")), Some(TIP));
        assert_eq!(at(&memory.wallet_index("b")), Some(9));
        set(IndexState::Indexing).await.unwrap();
        idle(&indexer).await;
        // The store moves an index only onto the child of its block.
        assert_eq!(at(&memory.wallet_index("b")), Some(TIP));
    }
}
