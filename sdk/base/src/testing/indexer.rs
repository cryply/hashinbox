//! A real [`Indexer`] over doubles, and stepping it until idle.

use std::{sync::Arc, time::Duration};

use crate::{
    Balances, BlockStore, Chained, Confirmer, Indexer, Next, TransactionIndexStore,
    WalletIndexStore,
};

/// An indexer over `chain` into `stores`, both kinds of index, at interval
/// zero: its wallet indexes settle with `balances` (none: they jump), its
/// transaction indexes with `confirmer` (none: they are given up).
pub fn indexer<S>(
    chain: impl Chained + 'static,
    stores: Arc<S>,
    balances: Option<Arc<dyn Balances>>,
    confirmer: Option<Arc<dyn Confirmer>>,
) -> Indexer
where
    S: BlockStore + WalletIndexStore + TransactionIndexStore + 'static,
{
    Indexer::both(
        Arc::new(chain),
        stores.clone(),
        stores.clone(),
        stores,
        balances,
        confirmer,
        Duration::ZERO,
    )
}

/// Steps `indexer` until it is idle.
///
/// # Panics
/// When a step fails.
pub async fn idle(indexer: &Indexer) {
    while indexer.next().await.expect("a step") != Next::Idle {}
}
