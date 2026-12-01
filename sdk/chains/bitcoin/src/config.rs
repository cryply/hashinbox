//! [`Config`]: one Bitcoin network's settings; [`Factory`]: the pieces
//! built from them, a stored network's service among them.

use std::{sync::Arc, time::Duration};

use base::{
    Asset, AssetInfo, AssetKind, FeeRateProviderCached, InputStore, NetworkConfig, Parts, Service,
    Storage, Tracking, WalletFactoryBroadcaster,
};
use error::{Context as _, Error, Kind, ResultExt as _, Wrap as _, ensure};
use serde::Deserialize;
use serde_json::json;

use crate::{AddressType, CHAIN_NAME, Chain, WalletFactory};
use crate::{BTC_DECIMALS, BTC_NAME, BTC_TICKER, Network};
use crate::{FeeRate, fee_estimator::Estimator, fee_rate::RateProvider, rpc::Client};

/// Everything one Bitcoin network needs; built in code with [`Config::new`]
/// or from a [`base::NetworkConfig`].
#[derive(Clone, Debug)]
pub struct Config {
    /// The network.
    pub network: Network,
    /// Blocks a block needs on top of it, itself included, to be final;
    /// 1 to 1000, default 6. Bitcoin has no finality of its own. Also the
    /// service's `confirmations`: `confirmation_depth - 1`.
    pub confirmation_depth: u64,
    /// P2WPKH (default) or `taproot`.
    pub address_type: AddressType,
    /// Confirmation target of the node's fee estimate, the rate now, in
    /// blocks; default 1: the next block.
    pub fee_target_blocks: u16,
    /// The lowest fee rate sent, in satoshis per 1,000 virtual bytes; also
    /// the rate when the node cannot estimate. Default 1,000 (Core's minimum
    /// relay rate).
    pub fee_floor: u64,
    /// How long a fetched fee rate prices sends, in milliseconds; default
    /// 60,000.
    pub fee_ttl_ms: u64,
    /// How often the indexer wakes, in milliseconds; default 30,000.
    pub interval_ms: u64,
    /// Blocks the indexer fetches per step; default 100
    /// ([`base::DEFAULT_BATCH`]). Lower it for a node that limits requests.
    pub batch: u64,
    /// Fractional digits a view shows of the native currency; none: all.
    pub display_decimals: Option<u32>,
    /// Positions below the tip a watch's start may be; none: no limit. At
    /// least `confirmation_depth - 1`.
    pub max_depth: Option<u64>,
    /// How sent payments are checked and bumped; default every 60 s, after
    /// 6 blocks, at most 5 times.
    pub tracking: Tracking,
}

/// The knobs a [`base::NetworkConfig`]'s `settings` may set:
/// `address_type`, `fee_target_blocks`, `fee_floor`, `fee_ttl_ms`,
/// `interval_ms`, `batch`, and the tracking's `check_ms`, `bump_after`,
/// `max_bumps`; an absent one keeps its default.
#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Settings {
    address_type: AddressType,
    fee_target_blocks: u16,
    fee_floor: u64,
    fee_ttl_ms: u64,
    interval_ms: u64,
    batch: u64,
    check_ms: u64,
    bump_after: u64,
    max_bumps: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            address_type: AddressType::default(),
            fee_target_blocks: 1,
            fee_floor: 1_000,
            fee_ttl_ms: 60_000,
            interval_ms: 30_000,
            batch: base::DEFAULT_BATCH,
            check_ms: 60_000,
            bump_after: 6,
            max_bumps: 5,
        }
    }
}

impl Config {
    /// The defaults around the two required values.
    #[must_use]
    pub fn new(network: Network) -> Self {
        Self::with(network, Settings::default())
    }

    fn with(network: Network, settings: Settings) -> Self {
        Self {
            network,
            confirmation_depth: 6,
            address_type: settings.address_type,
            fee_target_blocks: settings.fee_target_blocks,
            fee_floor: settings.fee_floor,
            fee_ttl_ms: settings.fee_ttl_ms,
            interval_ms: settings.interval_ms,
            batch: settings.batch,
            max_depth: None,
            display_decimals: None,
            tracking: Tracking {
                check: Duration::from_millis(settings.check_ms),
                bump_after: settings.bump_after,
                max_bumps: settings.max_bumps,
            },
        }
    }

    /// Rejects the value on its own, without I/O.
    ///
    /// # Errors
    ///
    /// For a depth outside `1..=1000`, a depth limit below
    /// `confirmation_depth - 1`, a zero fee target, fee floor or interval.
    pub fn validate(&self) -> error::Result<()> {
        ensure!(
            (1..=1_000).contains(&self.confirmation_depth),
            InvalidArgument,
            reason = "invalid_config",
            "Bitcoin confirmation depth must be between 1 and 1000"
        );
        let confirmations = self.confirmation_depth - 1;
        ensure!(
            self.max_depth.is_none_or(|limit| limit >= confirmations),
            InvalidArgument,
            reason = "invalid_config",
            "Bitcoin max_depth must be at least its confirmations ({confirmations})"
        );
        ensure!(
            self.fee_target_blocks != 0,
            InvalidArgument,
            reason = "invalid_config",
            "Bitcoin fee target must be positive"
        );
        ensure!(
            self.fee_floor != 0,
            InvalidArgument,
            reason = "invalid_config",
            "Bitcoin fee floor must be positive"
        );
        ensure!(
            self.interval_ms != 0,
            InvalidArgument,
            reason = "invalid_config",
            "Bitcoin interval must be positive"
        );
        Ok(())
    }

    /// BTC on this network.
    #[must_use]
    pub fn asset(&self) -> AssetInfo {
        AssetInfo {
            asset: Asset::native(self.network.into()),
            decimals: BTC_DECIMALS,
            name: Some(BTC_NAME.to_owned()),
            ticker: Some(BTC_TICKER.to_owned()),
            display_decimals: self.display_decimals,
        }
    }
}

impl TryFrom<&NetworkConfig> for Config {
    type Error = Error;

    /// Its network (by name) and native display, its
    /// `confirmation_depth` (`confirmations + 1`), and its knobs from
    /// `settings`.
    fn try_from(config: &NetworkConfig) -> error::Result<Self> {
        let settings = Settings::deserialize(&config.settings)
            .wrap(Kind::InvalidArgument)
            .with_reason("invalid_config")
            .context("Bitcoin settings")?;
        let network = Network::deserialize(json!(config.network.name))
            .wrap(Kind::InvalidArgument)
            .with_reason("invalid_config")
            .context("Bitcoin network")?;
        let mut built = Self::with(network, settings);
        built.confirmation_depth = config.confirmations.saturating_add(1);
        built.max_depth = config.max_depth;
        for asset in &config.assets {
            ensure!(
                asset.kind == AssetKind::Native,
                InvalidArgument,
                reason = "invalid_config",
                "Bitcoin has no tokens"
            );
            ensure!(
                asset.decimals == BTC_DECIMALS,
                InvalidArgument,
                reason = "invalid_config",
                "BTC has 8 decimals"
            );
            built.display_decimals = asset.display_decimals;
        }
        ensure!(
            base::Network::from(built.network) == config.network,
            InvalidArgument,
            reason = "invalid_config",
            "not a Bitcoin network"
        );
        Ok(built)
    }
}

/// Builds Bitcoin's pieces from a [`Config`]; as its
/// [`base::ServiceFactory`], a stored network's whole service.
pub struct Factory {
    config: Config,
}

impl From<Config> for Factory {
    fn from(config: Config) -> Self {
        Self { config }
    }
}

impl Factory {
    /// The block reader over `rpc`.
    ///
    /// # Errors
    ///
    /// For an invalid confirmation depth.
    pub fn chain(&self, rpc: &Client) -> error::Result<Chain> {
        Ok(Chain::new(rpc.clone(), self.config.confirmation_depth)?
            .with_max_depth(self.config.max_depth))
    }

    /// The wallet factory over `rpc`: coins from `inputs`; its fee rate
    /// from `rpc`, kept `fee_ttl_ms`.
    #[must_use]
    pub fn wallets(&self, rpc: &Client, inputs: Arc<dyn InputStore>) -> WalletFactory {
        let config = &self.config;
        let network: base::Network = config.network.into();
        let floor = FeeRate::from_sat_per_kvb(config.fee_floor);
        let provider = RateProvider {
            network: network.clone(),
            rpc: rpc.clone(),
            target_blocks: config.fee_target_blocks,
            floor,
        };
        let rates: Arc<dyn base::FeeRateProvider> = Arc::new(FeeRateProviderCached::new(
            Arc::new(provider),
            Duration::from_millis(config.fee_ttl_ms),
        ));
        let fees = Estimator {
            network,
            rpc: rpc.clone(),
            inputs: Arc::clone(&inputs),
            rates: Arc::clone(&rates),
            floor,
        };
        WalletFactory {
            rpc: rpc.clone(),
            inputs,
            address_type: config.address_type,
            rates,
            floor,
            fees: Arc::new(fees),
        }
    }
}

impl base::ServiceFactory for Factory {
    const CHAIN: base::Chain = CHAIN_NAME;

    fn new(config: &NetworkConfig) -> error::Result<Self> {
        Ok(Config::try_from(config)?.into())
    }

    /// Validates, and the service over `storage`, every part of it reaching
    /// the nodes through `client`; asks no node.
    fn service(&self, storage: &Storage, client: Arc<dyn ::rpc::Client>) -> error::Result<Service> {
        let config = &self.config;
        config.validate()?;
        let rpc = Client::new(Arc::clone(&client), config.network);
        let chain = Arc::new(self.chain(&rpc)?);
        let factory = self.wallets(&rpc, Arc::clone(&storage.inputs));
        let rates = Arc::clone(&factory.rates);
        Ok(Service::open(
            storage,
            client,
            Parts {
                chain: chain.clone(),
                wallets: WalletFactoryBroadcaster {
                    network: config.network.into(),
                    factory: Arc::new(factory),
                    broadcaster: Arc::new(rpc),
                },
                assets: std::iter::once(config.asset()).collect(),
                dated: Some(chain),
                balances: None,
                confirmer: None,
                confirmations: config.confirmation_depth.saturating_sub(1),
                tracking: config.tracking,
                rates,
                interval: Duration::from_millis(config.interval_ms),
                batch: config.batch,
            },
        ))
    }
}
