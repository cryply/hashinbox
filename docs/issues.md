# Known issues (2026-11-23)

Found by a three-part QA run against the live server on 2026-11-23 (indexing and nodes; sends,
broadcast and triggers; API, jobs, UI and data), on the real database, testnets only, with the code
at 07338c0. It also covers the findings from testing on 2026-11-20, and re-checks every item of
the 2026-11-19 list (its ids are kept in brackets). Paths are under `apps/server/` unless they
start with `packages/` or `sdk/`.

Priorities:
- **P1:** wrong data;
- **P2:** money safety, availability, performance and operability;
- **P3:** hygiene.

A fixed item is removed.

## What works

- **Sends:** every send in the run landed `final` with no bumps:
  - 9 sends: ETH and USDC on sepolia, about 3 min each (12 confirmations); SOL on devnet, 20–27 s;
  - back-to-back sends from one wallet took consecutive nonces;
  - each job released its pending legs at the end; no transaction index was left open;
  - balances add up on both sides, including the trigger sweeps and fund-gas.
- **Data consistency:**
  - every balance view equals its last leg's total (22 indexes);
  - running totals check out; no orphan rows; no leg above `indexed_at`;
  - `foreign_key_check` gives 0;
  - the 178 adjustments left are all non-zero (10 883 zero ones were deleted on 2026-11-20).
- **API:**
  - every GET matches its spec schema; `/v1/stats` matches SQL;
  - cursor walks have no gaps or duplicates (except the jobs list, item 29);
  - bad decimals and zero amounts get a synchronous 400.
- **Indexing:** sepolia and devnet keep up (lag 0). Devnet's `getBlock` goes to the Ankr node only
  (endpoint 14), with 0 failed calls.
- **Other:** pause/resume, reconcile, every UI page, the UI type check, `schema.d.ts` up to date.

## By design

- **Ether sent by contracts [X4]:** internal transfers appear in no transaction field or log, so
  they are not indexed. Correct a balance with
  `POST /v1/wallets/{id}/indexes/{asset}/reconcile`.
- **A settle loses the history of the blocks it skips:** when an index falls below the line (an
  outage, a slow node), it settles: it reads the chain's balance at a final block and writes one
  adjustment for the difference. Movements in the skipped blocks show as that adjustment, not as
  transactions. The balance stays exact (checked on chain for devnet USDC `7YBM…`: every adjustment
  equals the on-chain change of its window). A tradeoff, not a fault.
- **A failed trigger payment [G1]:** a trigger acts at most once per `since` window; the broadcast job
  owns retries. A job that fails for good failed for a real reason, so the trigger waits for its
  next window.

## Summary

No P1 is open.

| # | P | one line |
|---|---|---|
| 3 | P2 | The block reader reads blocks no index needs (an optimisation) |
| 6 | P2 | Off-curve recipient, send to self and over-balance get 202, then fail [A3] |
| 7 | P2 | A token send over the balance fails `invalid` instead of `insufficient-funds` |
| 8 | P2 | The UI send dialog can wait forever [U3] |
| 9 | P2 | Trigger rounds never run on a network that always finds new blocks |
| 10 | P2 | Trigger definitions that cannot work are accepted [G4, F8] |
| 11 | P2 | Failed jobs are never pruned; a failing trigger keeps queuing them [G5] |
| 12 | P2 | Trigger rounds run on networks with no triggers [G6] |
| 13 | P2 | No logs: failures are invisible [X3, R6] |
| 14 | P2 | A 429 inside an HTTP 200 batch is not seen as a rate limit |
| 15 | P2 | Timeouts multiply: one index step hung 5 minutes [T1] |
| 16 | P2 | Throttle waits have no limit; a cancelled call keeps its slot |
| 17 | P2 | A node answering garbage is never demoted [D] |
| 18 | P2 | HTTP 500 with a JSON-RPC body loses the node's code [R4] |
| 19 | P2 | `-32005` too many results is treated as a rate limit [R5] |
| 20 | P2 | A pruned primary node moves an index's start [H2] |
| 21 | P2 | The networks list asks every node live, and the UI polls it every 4 s |
| 22 | P2 | Ethereum downloads full blocks and all receipts [I3] |
| 23 | P2 | Solana reads every slot [I4] |
| 24 | P2 | The network transactions list scans and sorts everything [I5] |
| 25 | P3 | A new index shows balance `0` instead of unknown [X6] |
| 26 | P3 | Settle overwrites `birthday` |
| 27 | P3 | 41 old adjustments are counted in received/sent |
| 28 | P3 | API error shapes [A5] |
| 29 | P3 | List API inconsistencies [A1] |
| 30 | P3 | UI lists read only their first page [U5] |
| 31 | P3 | Parallel index creates all answer 201 [A7] |
| 32 | P3 | Endpoint add calls any URL, timeout uncapped [A8] |
| 33 | P3 | Error messages lose the HTTP status and the node's message |
| 34 | P3 | Confusing names and stats docs |
| 35 | P3 | Full scans on jobs and stats [I6] |
| 36 | P3 | Leftovers and small inconsistencies [Q1] |
| 37 | P3 | Trigger round costs: no fee snapshot, BTC estimate's second connection [F10, F12] |
| 38 | P3 | One node refusing `eth_getBlockReceipts` switches the chain to per-transaction receipts |

---

## P2: money safety and stuck payments

### 6. Some send errors only show after a 202. P2 · [A3]
- **What:** the API accepts these, and the job fails moments later:
  - an off-curve Solana recipient: 2 ms;
  - a Solana send to self: 2 ms;
  - more than the balance: ETH 0.2 s, SOL 4.9 s.
- **Fix:** check the recipient (curve, not self) and the spendable balance before queueing; answer
  4xx.

### 7. A token send over the balance fails as `invalid`. P2
- **What:** job 166929 ended `invalid: …execution reverted: ERC20: transfer amount exceeds balance`,
  not `insufficient-funds`.
- **Cause:**
  - the gas estimate overrides only the native balance (`sdk/chains/ethereum/src/rpc.rs:239`),
    so the call reverts (`:265`);
  - `Stop::built` labels it `invalid` (`usecase/workers/broadcast.rs:208-214`);
  - so the funds check never runs, against design 088.
- **Fix:** check the token's spendable balance before estimating, or map a revert caused by a short
  token balance to `insufficient-funds`.

### 8. The UI send dialog can wait forever. P2 · [U3]
- **What:** `ui/src/pages/wallets/_components/send.tsx` stops reading the job after "accepted" and
  waits for a leg with the first txid. It never sees a bump, a replacement or an expired version.
- **Fix:** follow the job to its end state.

## P2: triggers

### 9. Trigger rounds never run on a network that always finds new blocks. P2
- **What:** a round is queued only when an index step finds no new block
  (`usecase/workers/index.rs:186`; `sdk/base/src/indexer.rs:286`). On devnet every step finds one,
  so the job re-runs at once without a round (`index.rs:194`).
- **Evidence:** zero `solana:devnet` rounds in 24 h, against 2 294 on solana:mainnet. No devnet
  trigger exists yet, so this was not seen failing a live trigger.
- **Fix:** queue a round after any step that moves the confirmed position, or on a timer.

### 10. Trigger definitions that cannot work are accepted. P2 · [G4, F8]
- **What:** a trigger with amount `-1.0000000000000000000001`, ids `["garbage"]` and `since` 1e17 s
  got 201. Values are checked only when a round runs, and a no-op is silent.
- **Fix:** validate the amounts, ids, networks and `since` at create and update; answer 4xx.

### 11. Failed jobs are never pruned. P2 · [G5]
- **What:** 30 failed broadcast jobs, the oldest from 1794624727658. The prune job deletes only
  `triggers` jobs (`usecase/workers/prune.rs:31`). A trigger that keeps failing is never held.
- **Fix:** prune failed jobs after a retention; hold a trigger after N failures in a row.

### 12. Trigger rounds run on networks with no triggers. P2 · [G6]
- **What:** in 10 minutes: 113 rounds on solana:mainnet and 16 on ethereum:mainnet, neither with a
  trigger. That's about 1.4k rows an hour on solana:mainnet.
- **Fix:** queue a round only when the network has an enabled trigger.

## P2: RPC nodes, timeouts and visibility

The unstaged 091 change covers part of this:
- tracing logs to stdout and the `log` table, with `network`, `node` and `job_id`;
- the `rpc.http` event per request (`Traced`);
- endpoint disable, automatic on 401, 403, 404 and the wrong chain (the usecase `Guard`);
- node statistics in `network_endpoint_stats` (`Counter`), state by newest `network_endpoint_failure` row.

Items 14–16 are still open in it.

### 13. No logs: failures are invisible. P2 · [X3, R6]
- **What:**
  - the server log stays empty;
  - the transport builds every node with an empty logger (`usecase/transport.rs:319`, "No sink
    yet");
  - no wallet index ever has a `reason`;
  - `/health` `failures` are lifetime totals (devnet 4918, sepolia 342);
  - `last_failure` keeps a code but not its message, e.g. `-32602` (a range beyond the head,
    which the code already handles).
- **Fix:** the logging change. Also keep the last error per network and index, and count recent
  failures.

### 14. A 429 inside an HTTP 200 batch is not seen as a rate limit. P2
- **What:** the public devnet node answers a `getBlock` batch with HTTP 200 and `{"code":429}` in 8
  of 12 entries. `Failure::is_rate_limited` knows only -32005 and -32003 (`packages/rpc/src/error.rs:240-247`,
  `http.rs:171-177`). So the node is not demoted, and the step fails on decoding.
- **Fix:** treat code 429 (and "too many requests") as a rate limit. The `rpc.http` event already shows
  it (`rpc_errors`).

### 15. Timeouts multiply. P2 · [T1]
- **What:** one devnet index step hung for the job's 5 minutes, with ~4 node calls and 0 failures.
  Likely cause:
  - with `rpc.max_batch=1`, a batch of 10 becomes 10 requests in a row, each with the whole 15 s
    (`packages/rpc/src/decorators/split.rs:50-53`, `client.rs:245-251`), so up to 150 s per node;
  - two fallback nodes reach 300 s;
  - `Counted` sits above `Split` and counts a batch only when it ends, hence "0 failed".
  - Also: one call is Retry × every node × 15 s, a send waits for every node
    (`usecase/transport.rs:268-282`), and the 5-minute limit covers a whole run, not one step
    (`usecase/workers/index.rs:40-44`).
- **Fix:** one deadline per batch, not per split call. The 60 s step deadline (in the unstaged 091
  change) caps the damage.

### 16. Throttle waits have no limit. P2
- **What:** `Throttle::take` (`packages/rpc/src/decorators/throttle.rs:75-85`) reserves a slot and
  sleeps without a cap; the HTTP timeout doesn't cover the wait. A cancelled call (e.g. a 3 s tip
  probe) keeps its slot, so later calls wait longer.
- **Fix:** give the slot back on cancel; fail as rate-limited when the wait would pass the timeout.

### 17. A node answering garbage is never demoted. P2 · [D]
- **What:** `observe` counts only retryable failures (`usecase/transport.rs:426-432`), so a node
  that answers undecodable data stays first, and the index job fails every run. The test case is
  ignored (`tests/cases/mod.rs:63`).
- **Fix:** demote on a decode failure too.

### 18. HTTP 500 with a JSON-RPC body loses the node's code. P2 · [R4]
- **What:** `packages/rpc/src/http.rs:274-277` drops the body of a non-2xx answer, so a send that
  the node refused with a JSON-RPC error reads "outcome unknown".
- **Fix:** parse the JSON-RPC error from a non-2xx body.

### 19. `-32005` too many results is treated as a rate limit. P2 · [R5]
- **What:** `packages/rpc/src/error.rs:240-243` treats every -32005 as a rate limit, so the node is
  demoted and the Ethereum log fetch never splits its range (`sdk/chains/ethereum/src/rpc.rs:467`).
- **Fix:** tell "too many results" from a rate limit by its message or data, and split the range.

### 20. A pruned primary node moves an index's start. P2 · [H2]
- **What:** when the first node no longer serves a block, an unstarted index moves its start up
  (`sdk/base/src/indexer.rs:209-227`), even if another node serves it. The test case is ignored
  (`tests/cases/mod.rs:60`).
- **Fix:** try the other nodes before skipping.

### 21. The networks list asks every node live. P2
- **What:**
  - `/v1/networks` asks each network's nodes for their tip on every call, 0.5–2 s
    (`usecase/networks.rs:105-160`);
  - the Networks page polls it every 4 s (`ui/src/pages/networks/page.tsx:22,72`);
  - the layout fetches it on every navigation (`ui/src/layout.tsx:154,175`);
  - this burns node quota and slows pages.
- **Fix:** a cheap list from stored state; live tips on demand or every ≥30 s.

## P2: performance

### 3. The block reader reads blocks no index needs. P2 · optimisation
- **What:** each step starts at the last kept block, clamped up to the line
  (`sdk/base/src/indexer.rs:255-268`; `next(line, through)` is capped at the last kept block).
  A settled index waits near the confirmed position, ~120 slots above the line on devnet. The
  reader spends its calls on the blocks in between, never reaches the index, the line passes it,
  and it settles again. With 64 confirmations on Ethereum it matters less; it is an
  optimisation, not a fault.
- **Evidence:** on 2026-11-20 devnet sat exactly 131 slots behind and wrote ~15 adjustments a
  minute until `getBlock` moved to a faster node.
- **Fix:** when no index needs a block below the lowest index's next position, start there.
  The reorg check must then accept a run that doesn't link to the last kept block. Base change
  (needs approval).

### 22. Ethereum downloads full blocks and all receipts. P2 · [I3]
- **What:** every non-empty block is fetched in full, with all its receipts
  (`sdk/chains/ethereum/src/rpc.rs:105-130, 607-620`), whether or not a watched address is in it.
- **Fix:** filter by logs and addresses first; fetch receipts only for matching transactions.

### 23. Solana reads every slot. P2 · [I4]
- **What:** one `getBlock` per slot, ~2.5–4 a second on devnet. Free nodes can't sustain it:
  - public devnet answers 429 on batches;
  - Tatum free 429s, and refuses `getBalance` and `getTokenAccountsByOwner` (-16401);
  - Helius' key is exhausted.
- **Fix:** a paid node (today Ankr carries it), or read by address (`getSignaturesForAddress` per
  wallet), which needs its own design.

### 24. The network transactions list scans everything. P2 · [I5]
- **What:** the query scans the whole table, sorts it in a temporary B-tree and aggregates legs
  per row: 55 ms for 23 403 sepolia transactions (debug build).
- **Fix:** an index matching the order, and the legs joined after paging.

## P3: hygiene

25. **A new index shows balance `0` instead of unknown [X6].**
    - The view turns "no leg" into `'0'` (`COALESCE(c.total,'0')`). It shows until the first
      settle, and on Ethereum while the settle's block is above `network_index.confirmed`.
    - Fix: null until the first leg at or below confirmed.
26. **Settle overwrites `birthday`.**
    - `settle` sets `birthday = position` (`models/wallet_index.rs:708-718`), so every index shows
      a birthday minutes old, while its legs go back to `requested_from`.
    - The UI then says "history from #… (asked #…)" (`ui/…/watching.ts:36-38`).
    - Fix: rename the column to what it is (facts start here), or show `requested_from`.
27. **41 old adjustments are counted in received/sent.**
    - On sepolia `0x9569…` and `0xf150…` native, and devnet `7YBM…` USDC, older adjustments moved
      `total_received`/`total_sent`. The current rule counts them in neither
      (`models/leg.rs:254-259`).
    - `balance_confirmed_received` is too high there; the balances are right.
    - Fix: a one-off recompute.
28. **API error shapes [A5].**
    - A bad path param gives 400 `text/plain`. Unknown routes give 404/405 with an empty body.
    - Every body error, even a 3 MB body, gives one generic 400: no 413, no 415, no field named.
    - A 5 000-char id is echoed back whole.
    - `blocks/{position}` on an unknown network says "no live block" instead of "network is not
      configured".
29. **List API inconsistencies [A1].**
    - Every list answers its own key (`wallets`, `jobs`, …), not `{items, next_cursor}`.
    - A full last page still returns a `next_cursor`, then an empty page (`db.rs:141-142`).
    - Wallets, triggers and tags accept any cursor (200 `[]`); the other lists answer 400.
    - The jobs list pages by `updated_at`, so a job updated between two reads is never listed
      (`models/task.rs:378-388`).
    - Unknown query params are ignored; `?kind=bogus` gives 200 `[]`, while `?state=bogus` gives
      400.
30. **UI lists read only their first page [U5].**
    - Jobs, triggers, runs, tags and the mempool list (`jobs/page.tsx:104`,
      `triggers/page.tsx:85,92`, `view.tsx:54`, `chain.tsx:77`).
    - The 10 s refresh replaces "Older" legs (`wallet.tsx:138-171`).
    - A slow answer for an old wallet or network can overwrite the new one.
    - A null balance shows "0" (`wallet.tsx:46,51`).
31. **Parallel index creates all answer 201 [A7].**
    - 8 at once all got 201 for one row (check then insert, `usecase/wallets.rs:195-205`).
    - Fix: insert-or-ignore, and answer whether it created.
32. **Endpoint add calls any URL [A8].**
    - There is no host check (loopback, private IPs) in `usecase/networks.rs` `verify`.
    - `rpc.timeout_ms` is uncapped (`packages/rpc/src/http.rs:69-71`).
33. **Error messages lose detail.**
    - "JSON-RPC endpoint rejected the request" drops the HTTP status (`packages/rpc/src/http.rs:274-277`;
      only the error kind keeps it).
    - Node counters keep the last code, not its message.
34. **Confusing names and stats docs.**
    - `transaction_index.broadcasted_at` holds a block position; `transaction.broadcasted_at`
      holds Unix ms (`init.sql:244`). A name like `broadcast_tip` would be clearer.
    - Stats `movements` counts adjustments too; `tags` counts tag uses (5), not distinct tags
      (3).
35. **Full scans on jobs and stats [I6].**
    - The jobs list scans `q` and sorts; the status count scans `q`; the leg count scans the
      whole `leg_block` index. It's fast while `q` is small (3 287 rows).
    - Fix: an index on `(status, updated_at, id)`; running counters.
36. **Leftovers and small inconsistencies [Q1].**
    - 31 old-shape broadcast jobs show `txid: null`.
    - Triggers jobs 7415, 7444 and 7458 fail on "missing field `selected`".
    - Finished jobs show `run_at` ~50 s after their last update.
    - Legs and runs of unknown ids give 200 `[]`.
    - `/health` sepolia `blocks` reads 59 673 against 12 341 rows.
    - Ethereum block hashes have no `0x`.
    - `money.ts`'s header still says display units, and `displayOf` is unused.
    - `nodes.tsx` shows no `rps`.
    - A trigger update answers the rebuilt row (`last_round` null; `usecase/triggers.rs:165-179`).
37. **Trigger round costs [F10, F12].**
    - The BTC fee estimate runs `block_on` inside the round's DB read
      (`usecase/workers/trigger/mod.rs:97-113`).
    - Each fee term calls the estimator, with no snapshot per round (`amounts.rs:137`).
    - Low impact today: no Bitcoin network, and rounds take ~3 ms.
38. **One node refusing `eth_getBlockReceipts` switches the chain to per-transaction receipts until
    restart** (`sdk/chains/ethereum/src/rpc.rs:409-424, 662-666`). Not live: sepolia has one node.

## Cleanup

Left in the database (the API has no wallet DELETE):
- `ethereum.sepolia.0x7e5f4552091a69125d5dfcb7b8c2659029395bdf`, imported with the publicly known
  private key `0x…01`: remove by hand;
- `ethereum.sepolia.0x571c8a721f854c3423f39fe07c20fa4b672c442b` (generated key);
- watch-only `ethereum.sepolia.0x000000000000000000000000000000000000dead` and
  `solana.devnet.11111111111111111111111111111112`;
- `qa-send-sol` (`57LVrNVWcXxpL3SBEgkdNCUxZ8pGQrbpJxj2CrhbyZsv`, empty), `qa-send-eth`
  (`0xa27b3cbc6c301edd684ad1266cc519978eb398c6`), `qa-index-devnet-mint` (watch-only).

Node changes made on 2026-11-20, through the API:
- Helius removed (key exhausted);
- public devnet throttled to `rpc.max_batch=1&rpc.rps=2`, Tatum to `rpc.rps=3`;
- Ankr added at `rpc.rps=10`, with `getBlock` routed to it only;
- devnet settings `{"read_depth":150,"batch":20}`.

DB change on 2026-11-23: Ethereum `confirmations` set from 12 to 64 on sepolia and mainnet, as in
`seed.sql` (takes effect at the next start).

Backups:
- `.data/payment.db.before-087-20261120-150717` (before the 085 and 087 migrations);
- `.data/payment.db.before-batch-20261120-153235`;
- `.data/payment.db.before-zero-adjustments-20261120-162757`;
- `.data/payment.db.before-confirmations-64-20261123-121110`.

---

# Stability review (2026-11-27)

Collected by the stability review agents, 2026-11-27. One section per area; each issue has severity, evidence, `file:line` and the smallest lever.

### Priorities

**P1: money at risk or every send blocked**

1. One unbuildable wallet stops every send on every network (edge #1, test `ghost`).
2. A trigger round decides twice after a crash between its write and its ack: double send (edge #3).
3. Solana/Tron renew after a false "not found": second payment (edge #5).
4. Bitcoin with `max_depth`: a long outage forgets an in-flight payment and frees its coins: double spend (edge #7).
5. A sent payment's job fails `attempts-exhausted`: shown failed, never watched again, spend held (edge #2, test `exhausted`).
6. A reorg deeper than `confirmations` leaves a done send pending forever, spend held twice (edge #4, test `deeper`).

**P2: stalls, needless failures, scale**

7. `advance` rewrites every caught-up index each block: the writer, WAL and all address limits (limits lever 1).
8. WAL never shrinks (limits lever 4).
9. Hourly prune holds the writer for seconds; indexing stalls (limits lever 5).
10. Refused bumps and cancels loop forever (edge #6).
11. Build retry gives up after ~0.75 s (edge #8).
12. A fee spike at the first send fails the payment (edge #9).

**P3: slow reads, tidy-up**

13. `/v1/stats` 481 ms at 1M transactions (limits lever 2).
14. Network transactions list scans the table (limits lever 3).
15. Index retry backoff has no cap (edge #10).
16. Log indexes on mostly-empty columns; `trigger_run` and broadcast jobs never pruned (limits, lower priority).

### hashinbox limits review

> Note: the per-chain "max addresses" numbers are not chain capacity. They come from one design flaw: `WalletIndex::advance` (`apps/server/src/models/wallet_index.rs:573`) rewrites `indexed_at` of every caught-up index on every block, touched or not. Fix that (one per-network cursor, per-index rows only while catching up) and the address count stops mattering; node quotas and disk remain.

Scratch: `scratchpad/limits/` (live.db = VACUUM copy, perf.db = synthetic, bench.sh, gen.sql, q_*.sql).
Commit 0ba35e7. Laptop (macOS, APFS SSD). sqlite 3.51. No `ANALYZE` stats in prod (none in perf.db either).

#### 1. Space

Live DB: 242 MB file + 61 MB WAL. VACUUM copy 160 MB. 42 MB freelist (17 %). `log` = half the DB.

Bytes per row, table + all its indexes (`dbstat`):

| row | live | synthetic 1M | indexes on it | note |
|---|---|---|---|---|
| leg | 1014 B | 1078 B | 6 (PK text, transaction, block, wallet_index, seq, address) | indexes > table; ~85 B text ids repeated in each |
| transaction | 470 B | 488 B | 2 (PK text, block) | `bytes` empty on live |
| block | 460 B | 420 B | 4 | |
| log | 441 B | 430 B | 8 | 5 of 8 indexes mostly on NULL columns |
| wallet | – | 331 B | 3 | |
| wallet_index | – | 343 B | 3 | |
| q | 97 B | – | 3 partial | |
| market_candle_1h | ~100 B | – | 2 | 1.2k rows, tiny |
| network_endpoint_stats | 1 page | – | – | one row per endpoint, fixed |

Per received tx (1 tx + 1.2 legs + 0.2 new block): **~1.9 KB**.

Projections (data only, no WAL):

| scale | size |
|---|---|
| 1k wallets (1 index each) | 0.7 MB |
| 100k wallets | 67 MB (3 assets each: ~170 MB) |
| 1M wallets | 0.67 GB (3 assets: ~1.7 GB) |
| 1M tx | 1.9 GB (measured perf.db 2.36 GB incl. 1M logs, 100k wallets) |
| 10M tx | ~19 GB |
| log | bounded: ≤10k per job + ≤10k jobless per network → ~0.1–0.3 GB steady (live 79 MB) |
| q | triggers idle rows kept 24 h: ~40k rows/day at 11 triggers, ~4 MB |

#### 2. Indexing cost model

RPC (from code, subagent study; key points re-checked): no per-address RPC in steady state on any chain. Each block read whole, matched in memory. RPC load does not depend on N addresses. Only settles (ETH/BNB/SOL: 1–2 calls per index, max 8 per step) scale with *new* indexes.

SQL (measured on perf.db, 100k state-0 indexes, one network):

| query | per | time @100k idx | per idx | WAL |
|---|---|---|---|---|
| `wallet_index::db::advance` UPDATE…RETURNING | **every block** | 225 ms | 2.25 µs | **4360 pages = 17.9 MB** (179 B/idx/block) |
| `find_next` | every step | 127 ms | 1.3 µs | – |
| `find_behind` (sort on expression, temp b-tree) | every step | 119 ms | 1.2 µs | – |

Writer share per network ≈ N × (2.25 µs / T + ~5 µs / I) (2 steps per interval at tip). One SQLite writer shared by all networks, log batches and the API.

#### Limits table

| chain | T / I / batch | RPC calls per block | RPC limit vs N | writer 100 % at | **max indexes, 50 % writer** | WAL written per block per 100k idx | first bottleneck |
|---|---|---|---|---|---|---|---|
| ETH | 12 s / 12 s / 10 | 2 (block + block receipts) | none; ~0.3–0.9 rps | 1.6M idx | **~800k** | 18 MB (1.5 MB/s, 129 GB/day) | SQL; WAL volume |
| BNB | 0.45 s / 3 s / 10 | 2 (receipt fallback: 1 per tx) | 7.6–9.3 rps at N=0. 10 rps public node: barely; any settle burst falls behind | 150k idx | **~75k** | 18 MB (40 MB/s, 3.4 TB/day) | RPC headroom, then SQL + WAL |
| Solana | 0.4 s / 1 s / 100 | 1 getBlock (batches of 10) | 5–11 rps at N=0; public mainnet caps marginal | 94k idx | **~47k** | 18 MB (45 MB/s) | public node cap, then SQL |
| Tron | 3 s / 3 s / 10 | 2, sequential | 1–3 rps; daily free quota | 410k idx | **~200k** | 18 MB (6 MB/s) | RPC quota |
| Bitcoin | 600 s / 30 s / 100 | 2 (getblockhash + getblock v3) | ~0.2 rps; needs bitcoind (no Electrum/esplora) | ~6M idx | **~3M** | 18 MB / 10 min | backfill batch (100 × v3 blocks in a 60 s step) |

Shared writer: Σ over networks. All 4 mainnets with 3 assets/address: writer full at ~25–30k addresses.

Live check: `index.step` on live copy, solana devnet: 8 blocks/step, ~2.1 s, of which 1.3 s `wait_ms` (rate limit), lag 0–8 blocks. Keeps up now, at N ≈ 20.

#### 3. Query scale (perf server, 127.0.0.1:18090, median of 5, ms)

| endpoint | 1k tx | 10k | 100k | 1M | note |
|---|---|---|---|---|---|
| GET /v1/wallets?limit=100 | 3.6 | 3.7 | 4.0 | 3.9 | 100k wallets; keyset; balance view uses index seeks |
| GET /v1/wallets?limit=500 | 3.6 | 14 | 16 | 17 | ~34 µs per wallet |
| GET /v1/wallets/{id} (hot: 333k legs) | 0.9 | 0.9 | 0.9 | 8.8 | balance view fine; cost = pending legs |
| legs page | 1.4 | 1.9 | 2.5 | 3.1 | |
| GET /v1/wallets/tags | 0.7 | 0.8 | 2.2 | 16 | json_each over every wallet |
| **GET /v1/networks/{c}/{n}/transactions** | 6.6 | 31 | 49 | **146–188** | full scan + temp sort, every page |
| GET /v1/networks/{c}/{n}/blocks | 1.6 | 1.6 | 1.6 | 1.5 | |
| **GET /v1/stats** | 1.2 | 5.3 | 44 | **481** | dashboard polls every 10 s |
| GET /v1/logs (any filter) | 1.5 | 1.5 | 1.6 | 1.5 | indexes fine |
| GET /v1/logs/targets | 0.7 | 0.8 | 3.2 | 25 | DISTINCT over log_target |
| GET /v1/networks, /v1/jobs | <1 | <1 | <1 | <1 | |

Extrapolated 10M tx: transactions list ~1.5–2 s/page, stats ~5 s.

#### Slow queries with plans (perf.db, 1M tx)

- Stats `transaction::db::count_by_hour` — 405 ms
  ```
  SCAN transaction USING COVERING INDEX transaction_block
  SEARCH block USING INDEX sqlite_autoindex_block_1 (id=?)
  USE TEMP B-TREE FOR GROUP BY
  ```
  Same query forced `block CROSS JOIN transaction`: **28 ms** (SCAN block, SEARCH transaction_block).
- Stats `transaction::db::count` — 87 ms, `SCAN transaction` (full table, rows ~270 B).
- Network transactions page (`transaction::db::find_page`) — 109 ms SQL, `SCAN t` + `USE TEMP B-TREE FOR ORDER BY`. No index on (chain, network, position, order). The ORDER BY is on COALESCE expressions.
- `advance` — 225 ms per block @100k idx, see §2.
- `find_next`/`find_behind` — 120 ms per step @100k idx, scan every index of the network.
- Prune, 1M logs: jobless-per-network delete 2.1 s (980k rows), debug-age delete 1.0 s. One write txn, writer blocked meanwhile.
- Block prune — 0.32 ms per kept block row: scans every kept block below the line every hour, 200k blocks = 0.32 s, 2M blocks ≈ 3 s per network per hour.

#### 4. Issues

#### I1. Every block rewrites every wallet index row — `limit`
- Evidence: 100k indexes → 225 ms + 17.9 MB WAL per block. BNB/SOL write ~40 MB/s WAL at 100k. Writer full at ~94k (SOL) / 150k (BNB) indexes per network.
- `apps/server/src/models/wallet_index.rs:573-611` (`advance`), called per block from `apps/server/src/usecase/blocks.rs:75`.
- Lever: keep one network cursor; per-index `indexed_at` only for indexes behind it (or advance once per step, not per block: 10× less).

#### I2. find_next / find_behind scan all indexes each step — `perf`
- Evidence: 127 + 119 ms per step @100k. `find_behind` sorts on `COALESCE(indexed_at+1, birthday)`, no index.
- `apps/server/src/models/wallet_index.rs:518-570`.
- Lever: a partial expression index `ON wallet_index (COALESCE(indexed_at + 1, birthday)) WHERE state = 0`, or the same cursor as I1 (then only behind ones are read).

#### I3. Network transactions list = full scan + sort per page — `perf`
- Evidence: 6.6 → 146–188 ms from 1k to 1M tx. Plan `SCAN t` + temp b-tree. ~2 s at 10M tx.
- `apps/server/src/models/transaction.rs:497-536`.
- Lever: index `"transaction"(chain, network, position, "order")`, and query pending (`position IS NULL`) and mined separately so the ORDER BY matches it.

#### I4. /v1/stats is O(rows) and polled every 10 s — `perf`
- Evidence: 481 ms @1M tx (≈5 s @10M). 405 ms of that is `count_by_hour`, which drives from `transaction` not `block`. Forced order: 28 ms. Plus a full `COUNT` of transaction/leg/block each call. Long read snapshot also holds back WAL checkpoints.
- `apps/server/src/models/transaction.rs:464-495`; `apps/server/src/usecase/stats.rs` (read); UI poll `apps/server/ui/src/pages/dashboard/page.tsx:12,33`.
- Lever: `CROSS JOIN` (block first) in `count_by_hour` (one word, 14× faster). Then an index on `block(timestamp)`.

#### I5. WAL never shrinks; big transactions push it — `limit`
- Evidence: live WAL 61 MB. perf: one 300k-tx insert made WAL 2.48 GB, which stayed until a manual `wal_checkpoint(TRUNCATE)`. `advance` alone puts ≥18 MB into the WAL per block @100k idx.
- `apps/server/src/db.rs:31-32`: no `journal_size_limit`, no `wal_autocheckpoint` tuning.
- Lever: `PRAGMA journal_size_limit = 67108864;` in the connection pragmas. Optionally a periodic `wal_checkpoint(TRUNCATE)` in prune.

#### I6. log: 8 indexes, most on NULL columns — `perf`
- Evidence: log row 187–253 B, its indexes 188–243 B. `log_trigger`, `log_market`, `log_transaction`, `log_job`, `log_wallet` are full-size even though almost every row is NULL there (each 26 MB per 1M rows).
- `apps/server/init.sql:696-710`.
- Lever: make the five FK indexes partial `WHERE col IS NOT NULL` (equality filters still use them): ~-50 % log index bytes and fewer writes per log row.

#### I7. Hourly prune is one big write txn — `perf`
- Evidence: 1M logs → 2.1 s + 1.0 s in one `BEGIN IMMEDIATE`, writer blocked (≈5–7 BNB/SOL blocks). Above ~5 s other writers can fail on `busy_timeout` (`db.rs:21`). Block prune rescans every kept block each hour.
- `apps/server/src/usecase/workers/prune.rs:132-141`; `apps/server/src/models/log.rs:297-370`; `apps/server/src/models/block.rs:458-480`.
- Lever: delete in chunks (`LIMIT 10_000` per txn, loop); block prune from the last line, not from 0.

#### I8. leg costs ~1 KB, indexes > data — `limit`
- Evidence: 6 indexes on leg, each holding ~85 B text ids (PK, transaction, block, wallet_index_id). 10M tx ≈ 19 GB, ~60 % of it leg.
- `apps/server/init.sql:166-173`.
- Lever: none small. Long-term: integer rowid FKs instead of text ids. Check whether `leg_address` (79 MB per 1.2M) has a reader.

#### I9. synchronous = FULL in WAL mode — `perf`
- Evidence: fsync on every commit (per block per network, per log batch). Cheap on macOS, costly on Linux and cloud disks.
- `apps/server/src/db.rs:32`.
- Lever: `synchronous = NORMAL` (WAL stays consistent; a power cut can lose the last commits). Owner decides; broadcast records argue for FULL.

#### I10. Unbounded but slow: trigger_run, broadcast/failed q rows — `limit`
- Evidence: prune skips `trigger_run` and keeps every broadcast and failed job forever (`prune.rs:33-35`). `q` prune is a full scan (`SCAN q`), fine at 40k rows.
- `apps/server/src/usecase/workers/prune.rs:33`; `apps/server/src/models/task.rs:269-281`.
- Lever: none needed now. Watch the counts.

#### Not an issue
- Balance view `wallet_index_with_balance`: index seeks only. 333k-leg hot wallet = 8.8 ms (the pending-leg sum). List of 500 = 17 ms.
- Logs list with any filter: ≤1.6 ms at 1M rows.
- Log table stays bounded by its per-job and per-network caps.
- Prune works on live: debug older than 24 h ≈ 1 h of backlog, idle trigger jobs kept 24 h.

### Edge cases and failure modes: findings

Severities: funds | stuck | wrong | crash | perf | limit
New cases (unstaged, `apps/server/tests/cases/`): `ghost`, `exhausted`, `deeper` (all
`#[ignore = "finding: …"]`, all fail as described), `bumped` (passes: the bump path works).
Run: `cargo test --offline -p hashinbox --bin hashinbox -- tests::cases::suite::<name> --ignored`

Ranked by impact.

---

#### 1. One unbuildable wallet stops every send on every network — stuck

- Scenario: a keyed `wallet` row whose network is not built. Ways to get one: its network's
  settings stop parsing after an upgrade (`deny_unknown_fields`), its chain is left out of a
  build, the row belongs to a network that was removed or never registered, or a key that does
  not restore.
- Code: `Container::wallet` (`sdk/base/src/container.rs:148`) restores **every** keyed wallet
  through `Stores::find_all` (`apps/server/src/usecase/sdk/wallets.rs:27-55`). That fails at the
  first bad row (`?` on `from_pk`, line 47). `Broadcast::sign` maps the error to `Stop::Fail`,
  so every payment fails `invalid: no wallet factory for this network`. Bumps and renews break
  the same way (`replacement`, broadcast.rs:659).
- Evidence: `suite::ghost::ethereum::single`. Insert one row on network `ghost`, then send from
  a funded Sepolia wallet. The job fails at once: `"reason":"invalid: no wallet factory for this network"`.
- Also perf: every sign, bump and renew restores N keys (N = all keyed wallets, all networks).
- Lever: restore only the sender's row (look the wallet up by address). The smallest server-only
  fix is to skip rows whose network has no factory in `find_all`, and log them.

#### 2. A sent payment's job fails `attempts-exhausted` and is abandoned in flight — funds / stuck

- Scenario: the payment is recorded (sent or not), then 3 runs in a row return `Ack::Retry`.
  Causes: a locked or full SQLite file during `end()`, or a run past the 60 s policy timeout. For
  example, a slow node during a bump: each read takes 15 s, × 3 retries, × several reads.
- Code: broadcast `POLICY` keeps `Retry::DEFAULT`, which is 3 attempts with 250 ms × n backoff
  (`broadcast.rs:758`, `packages/tasks/src/worker.rs:69`). These paths return Retry after
  recording:
  - `retry(error)`, broadcast.rs:860;
  - `task.save`, broadcast.rs:864;
  - `end()` write, broadcast.rs:749-750;
  - the executor timeout, `packages/tasks/src/executor.rs:162`.
  `Job::settle` fails the job `attempts-exhausted` (`packages/tasks/src/job.rs:179`) and never
  calls `end()`. The result:
  - no outcome;
  - nothing more is watched, bumped or cancelled;
  - the pending rows and indexes stay. If the transaction drops from the mempool, its spend
    stays held for ever.
  The API shows `failed` for a payment that may have landed, so a client that resends pays twice.
- Evidence: `suite::exhausted::ethereum::single`. A `transaction_index` delete is refused
  ("disk full") once the send is final. About 1.7 s later the job is
  `"state":"failed","reason":"attempts-exhausted: injected: disk full"` with `sent:true`, and it
  stays failed after the fault clears.
- Lever: once `task.state()` is `Some` (recorded), map every `Ack::Retry` to
  `Ack::Again(next_check, reason)`. A recorded payment then always reaches `end()`. Or set the
  policy to `retry: FOREVER`.

#### 3. A trigger round decides twice after a crash between its write and its ack — funds

- Scenario: a round commits its `trigger_run` and broadcast jobs (`trigger/mod.rs:163`
  `save`). Then the process dies, or the executor's `task.update()` fails
  (`executor.rs:186`, `let _ = task.update()`: "healed by the claim's lease").
- Code: the round's own task row is not part of `save()`. After the lease (65 s) the round is
  claimed again. The broadcasts it queued are newer ids, so they neither block it nor make it
  skip (`job.rs:151-157`: only Running, or Pending *ahead*, blocks). They have not run yet, so
  nothing is held: pending rows are written only by the broadcast's own build. The rerun reads
  the same spendable balances and fires again, so each payment is queued twice.
- Evidence: reasoning (a 65 s lease is beyond the harness's 30 s patience).
- Lever: in `save()`, mark the round's task row done in the same write, fenced by its attempt,
  as `Broadcast::record` does with `task::db::update`.

#### 4. A reorg deeper than `confirmations` leaves a done send pending for ever — wrong / stuck

- Scenario: a send is final and its job done. A reorg goes below its block, and the chain mines
  it again in a block that is now below the line.
- Code: `blocks::delete_from` (`usecase/blocks.rs:121-125`) sets our transaction pending again
  and caps the indexes. The wallet index is then behind the line and is closed by a balance read
  (`index/wallet.rs:306`, a jump), so the re-mined block is never kept. The transaction index was
  deleted at `end()`, so nothing resolves the pending row. Its legs hold the spend again on top
  of the settled balance. The send and fee legs are gone from history, and the job still says
  succeeded.
- Evidence: `suite::deeper::ethereum::single`. Afterwards `balance_confirmed` is 0.7499… (right)
  but `balance_confirmed_spendable` and `balance_pending` are 0.4999… for ever. Only the deposit
  leg is left.
- Related: a restart after downtime past the confirmations also jumps every index. An in-flight
  send is then settled by receipt, and `end()` deletes its never-kept row, so the history of
  that send is lost (wrong, but no funds held).
- Lever: in `delete_from`, give each of our transactions that is pending again and has no live
  index a `transaction_index` from `from`. The existing confirm/settle path then resolves or
  frees it. Config lever: bound confirmed by the node's `finalized` (see finding `finalized`).

#### 5. Solana (and Tron) renew after a false "not found" — funds

- Scenario: the server is down longer than `read_depth` (1000 slots, about 7 min) while a
  payment is in flight, and the node keeps no transaction history.
- Code: the transaction index is behind the line, so `close_one` uses
  `confirm → finalized_in` (`solana/src/chain.rs:132`,
  `getSignatureStatuses searchTransactionHistory`, `rpc.rs:377`). A node without history answers
  null, which is treated as not mined → `settle` → `Missing` → `expired` (height past
  `expires_height`). Then `renew` (broadcast.rs:620, :892) signs and sends a **new payment** on
  a fresh blockhash, though the first one landed.
- Evidence: reasoning (no Solana mock).
- Lever: `confirm` must answer "not answerable" (`Ok(None)`), not "not found", when the node's
  history (`getFirstAvailableBlock` / `minimumLedgerSlot`) does not reach `broadcasted_at`.
  Alternatively, never `renew` a version whose absence came from a settle rather than read
  blocks: end it `expired` for a human.

#### 6. Refused bumps and cancels loop for ever without raising the fee — stuck

- Scenario: the node refuses each replacement (e.g. `replacement transaction underpriced`,
  because its price bump is above 10%), and the original's fee is too low to land.
- Code: a refused bump is undone (`restore`, broadcast.rs:580-591). Its builder state is
  dropped, so the next bump is again built +10% over the *original*. `bumps` still counts up, so
  after `max_bumps` it switches to cancels, each also +10% over the original and refused the same
  way. The job never ends: no terminal state, the spend held, a resend every check.
- Evidence: reasoning (the mock accepts any replacement; `bumped` shows the happy path works).
- Lever: keep the refused version's fee as the floor for the next one (save its builder state on
  restore). Or end the job with `stuck` after N refused cancels.

#### 7. Bitcoin with `max_depth`: a jump forgets an in-flight payment — funds

- Scenario: `max_depth` is set and the server is down for more than `max_depth` blocks.
- Code: there is no Bitcoin `Confirmer`, so the transaction index's `close_one` gives up
  (`index/transaction.rs:413`). `give_up` forgets the pending row (its coins are free again), and
  the job ends `Forgotten` (broadcast.rs:899). The payment may have been mined in the gap, or may
  still be in the mempool, where a new send on the same coins replaces it (RBF).
- Evidence: reasoning.
- Lever: keep a given-up payment's row held (state `stuck`, for a human) rather than freeing its
  coins. Or add a Bitcoin confirmer (`getrawtransaction` / `gettxout`).

#### 8. Build retry is 3 attempts in about 0.75 s — limit

- Scenario: the node blips for under a second while a payment signs (nonce, gas or fee read).
- Code: `Stop::Retry` → `Ack::Retry` with the default retry policy → the job fails
  `attempts-exhausted`. An API payment is lost; a trigger re-decides next round, which is fine.
- Lever: a longer backoff before record, e.g. `Retry { attempts: 10, backoff: 2s }`.

#### 9. A fee spike at the first send fails the payment — limit

- Scenario: the base fee rises past `max_fee` between estimate and send.
- Code: `max fee per gas less than block base fee` → `FeeTooLow`, `Rejected`
  (`ethereum/src/rpc.rs:688-692`) → `Sent::Refused` → the job ends `refused`. There is no
  re-sign.
- Lever: on a first-send `FeeTooLow`, drop the version and re-sign at a fresh rate (as `renew`
  does).

#### 10. Index retry backoff grows without bound — perf

- Code: `FOREVER = Retry { attempts: MAX, backoff: 1s }` and the wait is `backoff × attempts`
  (`workers/mod.rs:25`, `job.rs:183`). After an outage of T seconds the next try is about
  `sqrt(2T)` s away: about 7 min after a day, about 18 min after a week. `Again` resets it.
- Lever: cap the wait (e.g. `min(…, 60 s)`).

---

#### Existing ignored findings (in the suite)

- `stale` — wrong: a primary stuck on a dead fork is kept until the 120 s refresh; its block
  and leg stay live.
- `pruned_one` — wrong: a pruned primary's null receipts move an index's start up, so a deposit
  is missed, although another node serves the block.
- `broken` — stuck / perf: a node answering garbage is never failed over; the index fails every
  interval.
- `finalized` — wrong (feeds #4): confirmed is `tip - confirmations`, not bounded by any node's
  `finalized`. Triggers and "final" act on blocks a deep reorg can take back.

#### Checked and OK

- Lost or unsure broadcast: `Unsure` → sent, the same bytes resent; `already known`, or a
  refusal with a reason, is checked by `eth_getTransactionByHash` (`rpc.rs:349-357`).
- A crash mid-send: `record` writes the rows and the job state in one fenced write. A rerun
  never re-signs and resends the same bytes.
- Clock jump or lease steal: every state write is fenced by attempt
  (`task::db::update … attempt`).
- Nonce: max(pending count, in-flight + 1). Sends of one sender are serialized by topic.
- A round beside a broadcast: the topic lock plus `OnLock::Skip`. Funds are checked again at
  record (`save_pending`).
- A shallow reorg of a pending or mined send: it goes pending again and is read again (`reorg`).
- A bump (EVM): `bumped` passes. The original lands after a replacement, and the job is done
  with one spend.

#### Top-5 levers

1. Restore only the sender's wallet in `Container::wallet`, or skip rows of networks not built
   (#1).
2. Broadcast: once recorded, never `Ack::Retry`; use `Again` or `FOREVER`, so every payment
   reaches `end()` (#2, #8).
3. Trigger round: mark its own task row done inside `save()`'s write (#3).
4. Treat the absence of a transaction learned by a settle as unknown, not missing: Solana
   history check, Bitcoin give-up keeps funds held (#5, #7).
5. Re-watch our transactions that a reorg makes pending again, and bound confirmed by the
   node's `finalized` (#4, `finalized`).

### Watch-only wallets

Question: can a watch-only wallet (`wallet.secret IS NULL`) ever reach signing or broadcast?
Short answer: no. Every path refuses it before any job holds funds. The gaps are in triggers:
one watch-only wallet in a trigger's wallets blocks that trigger's keyed wallets.
New cases (unstaged, `apps/server/tests/cases/`): `watched` (passes), `mixed`
(`#[ignore = "finding: …"]`, fails as described).
Run: `cargo test --offline -p hashinbox --bin hashinbox -- tests::cases::suite::<name> --include-ignored`

---

#### W1. One funded watch-only wallet refuses the whole trigger; its keyed wallets never pay — P2 — FIXED: send skips sources without a key (test `mixed` passes)

- What happens: a trigger's wallets (`This`, a tag, or ids) include a keyed wallet and a funded
  watch-only one. `Transfer::run` walks the payments and checks `from.keyed` per payment, after
  the amount. The first watch-only source with a positive amount `ensure!`-fails the whole
  action. Jobs already built for keyed sources are dropped. The round records `refused`, queues
  nothing and holds nothing. This repeats every round (each new tip) with a
  `trigger.refused` warn, until someone removes the wallet or tag. A watch-only wallet with zero
  balance is skipped quietly, so the trigger works until the wallet is funded, then stops.
- Code: `apps/server/src/usecase/workers/trigger/actions.rs:121-136` (the check is at 132-136);
  the refusal is logged at `apps/server/src/usecase/workers/trigger/mod.rs:132`.
- Evidence: `suite::mixed::ethereum::single`. One keyed and one watch-only wallet, both 1 ETH,
  are selected by ids, with a 0.25 payout. `last_round`:
  `{"checked":true,"kept":2,"jobs":0,"refused":"source 0x…bb is not keyed here"}`.
- Smallest lever: in the loop, `continue` past a source that is not keyed (the same way a zero
  amount is skipped), and count it in the stats. Keep the refusal only when no source is keyed.
  Or drop non-keyed indexes from the source side before the walk.

#### W2. Creating a trigger does not refuse a watch-only source named by id — P3 — WONTFIX: watch-only triggers are intended (e.g. notify actions); send skips them

- What happens: `POST /v1/triggers` / `PUT /v1/triggers/{id}` run only `Trigger::validate`
  (shape, asset configured). A send whose `source` is `select.ids` naming only watch-only
  indexes is accepted with 201. Then every round refuses it (W1). The mistake is known at create
  time, but it shows up later as a per-round warning.
- Code: `apps/server/src/usecase/triggers.rs:217-225` (`check`), called at 113 and 177.
- Lever: in `check`, when `source` is `Select(Ids)`, look up each id's wallet with
  `wallet::db::is_keyed`, and refuse 422 if any is not keyed. Tags and `This` stay dynamic,
  which W1 covers.

#### W3. The UI trigger form offers watch-only wallets as a send's "from" — P3 — WONTFIX: watch-only wallets are valid trigger sources

- What happens: the "from" and "to" pickers share `indexes(choices)`. Watch-only indexes are
  listed as sources, labelled "watch only". Picking one builds a trigger that W1 refuses every
  round. The rule is "no ability = element absent", so watch-only wallets should not appear in
  the source picker.
- Code: `apps/server/ui/src/pages/triggers/_components/action.tsx:35` (source `TargetWords`),
  `apps/server/ui/src/pages/triggers/_components/parts.tsx:66` (`indexes(choices)`, every
  wallet), `apps/server/ui/src/pages/triggers/_components/forms.ts:108-122`.
- Lever: pass a `keyedOnly` flag to the source `TargetWords` / `SelectorWords`, and filter
  `indexes(...)` by `keyed` there. The destination stays unfiltered.

#### Checked and fine

- `POST /v1/wallets/{id}/transactions`: `wallet::db::is_keyed` is checked before any amount,
  index or queue work, and returns 422 `the wallet holds no key here`. No job, no hold
  (`apps/server/src/usecase/wallets.rs:369-374`). Proven by `suite::watched` (422, no broadcast
  job, spendable = confirmed).
- There are no other send, payment build, estimate, fee or sign/verify-message endpoints. The
  only enqueuers of `Broadcast` are `wallets::send` (wallets.rs:414) and the trigger
  `Transfer` (actions.rs:137). Both check keyed.
- Broadcast worker, if a watch-only intent ever got in: `Container::wallet` only sees keyed
  rows (`find_keyed`), and answers `InvalidAddress` (non-retryable,
  `sdk/base/src/container.rs:155`). `Broadcast::sign` maps that to `Stop::Fail("invalid: no
  wallet of this address")` (broadcast.rs:324) before anything is recorded or held. No retry
  loop.
- Bump, cancel, renew and resend run only on a job that was already signed, so its sender was
  keyed. A key cannot be removed: there is no wallet delete, and nothing sets `secret` to NULL
  (`insert` only fills it, `models/wallet.rs:466-480`). The "keyed wallet loses its key" path
  does not exist.
- Watch-only → keyed: importing the key fills the row (`UPDATE … WHERE secret IS NULL`,
  wallet.rs:474), and the answer re-reads it (`keyed: true`). `find_keyed`, `is_keyed` and the
  `wallet_index_with_balance.keyed` view column are all live reads, so the next send or round
  sees the key at once. There is no cache to go stale.
- Bitcoin import of a key whose configured `AddressType` differs from the watched address: with
  `address` given, it is refused 400 `the key derives …`. Without `address`, it creates a second
  keyed row and the watched one stays watch-only. This is the known open item on restore
  `AddressType`, not a broadcast risk.
- Spendable and held math: a watch-only wallet never has a pending send of ours, so
  `balance_confirmed_spendable` = confirmed (proven in `suite::watched`). A refused trigger
  round holds nothing.
- Fee pricing by recipient (`wallet_index::db::find_held`, `AND keyed`, wallet_index.rs:464)
  does not count a watch-only recipient as holding. This is deliberate and conservative: an
  outside key can empty that wallet. It is covered in `tests/pipe.rs`.
- UI wallet page: `Send` and the send dialog render only when `sends && wallet.keyed`
  (`ui/src/pages/wallets/_components/wallet.tsx:288,314`). Nothing else in the UI posts a send.
- Generated clients (`apps/server/clients/*`) only carry the `keyed` field and the endpoint doc.
  They have no local logic.
