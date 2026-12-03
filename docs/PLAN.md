# Deriv Pattern Copy Trader: plan

> Status: **open questions answered (§7), 2026-12-02. Next: M1 once the plan is approved.**
> The brief names this file. It replaces the usual `plans/` location. `plans/` will still be gitignored at `git init` (M1).
> Read `docs/LARAVEL_ANALYSIS.md` first.

## 1. Goal
A Tauri 2 + Rust desktop app for Linux and Windows. It watches a **master** Deriv account and records each settled master contract as 1 (win) or 0 (loss). When the log's suffix matches the user's pattern, the app places **exactly one** trade on the **follower** account, tracks it to settlement, and repeats until Stop or an auto-stop limit. The app talks only to Deriv.

## 2. Deriv integration (corrects the brief)
The brief assumes the legacy `authorize` WebSocket. The Laravel app, and this one, use Deriv's **new API**:

```
PAT token ──REST GET /trading/v1/options/accounts──▶ pick account (demo/real)
          ──REST POST /accounts/{id}/otp──▶ data.url (wss://api.derivws.com/trading/v1/options/ws/{demo|real}?otp=…, single use, 120 s)
          ──WS connect──▶ already authenticated; no authorize message
```

- **Reconnect = new OTP + new socket.** "Re-authorize" means calling OTP again.
- Every REST call needs `Deriv-App-ID`. A PAT-type app ID must exist (Q4).
- One token can hold several accounts. Settings store `(token role, account_id)`. Master and follower may share one token if the accounts differ (Q7).
- WS JSON uses `underlying_symbol`. POC money fields arrive as strings, so the app parses a string or a number.

## 3. Architecture

```
┌──────── Svelte UI ────────┐   commands (invoke)   ┌───────────── Rust core ─────────────┐
│ top bar · settings · log  │ ───────────────────▶ │ commands.rs                          │
│ match history · stats     │ ◀─────────────────── │ events.rs (emit: typed, specta)      │
└───────────────────────────┘   events (no polling)│                                      │
                                                   │ engine/ (one tokio task, owns state) │
                                                   │   ▲ mpsc EngineCmd  │ mpsc → emit     │
                                                   │ deriv/ client ×2 (master, follower)  │
                                                   │ store/ sqlite · keyring · plugin-store│
                                                   └──────────────────────────────────────┘
```

- **One actor owns the session state.** Each Deriv client task forwards parsed events (`MasterBuy`, `MasterSell`, `FollowerBuyAck`, `FollowerPoc`, `Disconnected`, `Reconnected`, `Balance`) into one `mpsc` channel. The engine is the only writer of state, so no locks guard trading decisions.
- Each **client task** keeps one socket and handles:
  - a `req_id` counter and a `HashMap<req_id, oneshot::Sender>` for request and response;
  - subscription routing by `msg_type` and `subscription.id`;
  - a ping every 30 s, with a reconnect if no pong comes within 10 s;
  - backoff of `min(300, 5·2^(n−1))` s with jitter, copied from Laravel. M2 may start it at 1 s, since a desktop app has one user;
  - a fresh OTP on each reconnect, then a re-subscribe;
  - stopping the session on a 401 (token rejected).
- Rate limiting: a token bucket per socket for the trade bucket. `RateLimit` errors back off. See the analysis: sources disagree, and the app's volume is low either way.

### State machine (engine/session.rs)
```
Idle ──Start──▶ Armed ──log suffix == pattern──▶ Matched
                  ▲                                  │ (Q1-A: wait for master's next buy; filter/limits pass)
                  │                                  │ (Q1-B: immediately)
                  │                                  ▼
                  │                              BuySent ──buy ack──▶ FollowerTradeOpen ──POC is_sold──▶ Settled
                  │                                  │ socket lost, no ack                                    │
                  │                                  ▼                                                     │
                  │                              BuyUnknown ──reconcile──▶ FollowerTradeOpen | Armed        │
                  └──────────────────────────── (auto-stop? → Stopping/Idle) ◀──────────────────────────────┘
```
Never-duplicate rules (decided):
1. Each match gets a `match_id` (UUID). The `match_events` row is written as `buy_sent`, with `match_id UNIQUE`, **before** the `buy` goes out. The engine buys only from `Matched`, and leaves `Matched` before it sends.
2. If the follower socket drops between `buy` and its response, **or the request times out**, the state becomes `BuyUnknown`. The client still delivers a late `buy` response as a stream message, and reconcile uses it. After reconnecting, the engine reconciles:
   - from the follower `transaction` stream (subscribed all session as a second confirmation path);
   - else from `portfolio` / `profit_table` since `sent_at`, matching on symbol, contract type and stake.
   - If no contract is found, the match is marked `buy_failed`. **No automatic rebuy, ever.**
3. Open follower contract plus disconnect: on reconnect, call `proposal_open_contract {contract_id, subscribe:1}`. Never buy again. Per-contract POC subscriptions are tracked by the engine, not by the client's persistent subscription list, which is re-sent on every reconnect.
4. A master sell with an unknown buy price (the contract opened before Start or during a gap) triggers a POC fetch by `contract_id`, so the outcome is still logged. Laravel dropped these outcomes.
5. Master trades **placed** during a master disconnect are not copied late (Laravel rule). Outcomes from the gap: Q8.
6. **Outcome order (M4).** A `NeedsContract` fetch, or a gap backfill, can resolve after later sells. Hold later outcomes until it lands, or order them by sell time, so `10` never becomes `01` in the log.
7. **Unverified POC fields (M4).** The contract parser relies on `tick_count`, `shortcode`, `barrier`, `high_barrier`/`low_barrier`, `duration`/`duration_unit` and `date_start`/`date_expiry`, none of which the live POC example showed. On the first demo master buy, log the POC field names and types (no values). If every Rise/Fall copy is rejected as "not provably Rise/Fall", check whether the new API gives Higher/Lower their own `HIGHER`/`LOWER` types.

Known differences from Laravel (M3):
- A follower buy that fails after a match still leaves the log cleared, because the brief says to clear on match. Laravel moved its offset only after a successful buy.
- The `RF` filter group covers `CALL`/`PUT` only, not `CALLE`/`PUTE`, the same as Laravel.
- **Wait-for-loss was dropped** (2026-12-03, user decision). With a mandatory pattern, the losing streak at copy time is set by the pattern itself. Use an all-zero pattern (e.g. `000`) to require losses in a row.
- Once the stop-loss budget left is below the 0.35 minimum stake, the session stops instead of staying armed forever.

### Shutdown
- Stop: no new matches. The open follower contract keeps its POC subscription until it settles, and the UI shows "finishing 1 open trade".
- Window close while a trade is open: a confirm dialog offers "keep tracking in background", "close anyway (contract settles on Deriv; history fills on next launch)" or "cancel".
- On next launch, rows still marked `open` or `buy_sent` are re-checked with POC or reconciliation.

## 4. Module layout
```
src-tauri/src/
  lib.rs, main.rs          Tauri setup, plugins (store, single-instance), tracing, command registration
  commands.rs              save_token, clear_token, list_accounts, get_settings, save_settings, start, stop, history, export_csv, active_symbols
  events.rs                ConnectionStatus, Balance, MasterOutcome, LogChanged, MatchEvent, FollowerUpdate, SessionStats, EngineError
  deriv/
    rest.rs                accounts, otp (reqwest + rustls)
    client.rs              socket task: req_id router, subscriptions, ping, reconnect
    messages.rs            typed requests/responses (string-or-number serde helper)
    errors.rs              Deriv code / HTTP → DerivError → user message
    limiter.rs             trade-bucket token bucket + RateLimit cooldown
  engine/
    mod.rs                 actor loop
    pattern.rs             validate ^[01]{1,20}$, suffix match            (pure, tested)
    contract.rs            port of MasterContractParser                   (pure, tested)
    master.rs              port of MasterStreamProcessor outcome logic    (pure, tested)
    session.rs             state machine, auto-stop, stake rules           (pure, tested)
    trader.rs              follower proposal→buy, POC tracking, reconcile
  store/
    db.rs                  rusqlite bundled, migrations (user_version)
    secrets.rs             keyring: service "deriv-copy-trader", users "master" / "follower"
src/                       Svelte 5 + TS + Tailwind v4
tests/mock_deriv.rs        tokio WS mock: otp, buy, POC settle, drop mid-contract, RateLimit
.github/workflows/build.yml  tauri-action, ubuntu-22.04 + windows-latest
```

### SQLite schema (v1, as built in M6)
File: `<app data dir>/history.sqlite3`. WAL with `synchronous = FULL`, so the row written before a buy survives a power cut. Migrations are numbered by `PRAGMA user_version`.
- `sessions(id, started_at, ended_at, stop_reason, pattern, master_account, follower_account, currency, settings_json)`. On launch, a session with no `ended_at` (crash or forced close) is closed with `stop_reason = appClosed`.
- `master_outcomes(id, session_id, contract_id, win, recorded_at)`, `UNIQUE(session_id, contract_id)`. Written in log order.
- `match_events(id, match_id UNIQUE, session_id, matched_at, master_contract_id, follower_contract_id UNIQUE, symbol, contract_type, log_snapshot, pattern, stake, status, profit, message, updated_at)`
  - `status`: `buySent | buyUnknown | open | won | lost | buyFailed` (the `MatchStatus` serde names).
  - Times are Unix milliseconds.

### Recovery of unfinished trades (M6)
When the follower connects, rows still `buySent`, `buyUnknown` or `open` from **ended** sessions on **the same follower account** are looked up again. Recovery only reads; it never buys or sells.
- No contract id: search `portfolio`, then `profit_table`, using the same matcher as the engine's reconcile (symbol, type, stake, bought after the match), skipping contracts already tied to another match. If found, the row becomes `open`. If not, it becomes `buyFailed` ("app closed before Deriv confirmed this buy").
- With a contract id: a one-off `proposal_open_contract`. A sold contract settles the row (profit ≤ 0 is a loss). An unsold one is checked again after its `date_expiry` (at most every 30 s) while the app runs, or on the next launch.
- Rows of another follower account are left untouched until that account is connected again.

## 5. Reuse analysis
| Area | Approach | Reason |
|---|---|---|
| Contract copy rules (`MasterContractParser`) | **Reuse (port 1:1)** | Already handles Rise/Fall vs Higher/Lower, relative barriers and the duration fallbacks; port its tests too. |
| Pattern match, filter (`CopySetting`) | Reuse (port) | Same suffix semantics. "Clear the log" replaces the offset counter. |
| Outcome rule (`MasterStreamProcessor`) | Reuse + extend | Adds the POC fallback for an unknown buy price. |
| Stake / martingale / compound / TP-SL / wait-for-loss (`CopyTradeJob`) | Reuse what Q5 keeps | Pure functions in `session.rs`. |
| Settlement (`SettleCopyTradeJob`, sweeper) | Replace | POC subscription plus a re-check on reconnect replaces delayed polling and the `profit_table` sweeper. |
| Listener lifecycle, cache mutexes, queues, OAuth refresh, users, admin | Drop | Not needed in a single-user desktop process. |

Duplication risk: **Low.** There is a single Rust implementation and the Laravel app is not touched.

## 6. Milestones (a commit after each; summary at the end of each)
1. **Scaffold + CI**: `git init`; `.gitignore` covers `plans/`, `target/`, `node_modules/`, `*.db` and `.env`. Tauri 2 + Svelte 5 + Tailwind v4 + specta. Release profile. GitHub Actions builds `.deb`/`.AppImage`/`.msi`/NSIS.
2. **Deriv client + auth**: keyring, REST accounts/OTP, socket task, live balance subscriptions, account picker, top-bar chips, error mapping. Mock WS server harness.
3. **Pattern engine + tests**: `pattern.rs`, `contract.rs` (ported tests), `master.rs`, `session.rs` state machine and auto-stop. Edge cases: overlapping patterns, a pattern longer than the log, a match on the first outcome, a limit hit mid-trade.
4. **Follower execution + settlement**: proposal→buy, BuySent/BuyUnknown reconcile, POC tracking, recovery after a disconnect mid-contract. Mock tests, then a **manual demo-account run**.
5. **UI**: layout from the brief, onboarding (3 steps, plus a link on creating a PAT with **trade** scope), shortcuts, dark/light.
6. **Persistence + history + CSV export**; recovery of open rows on launch.
7. **Packaging**: size, RAM and CPU checks against the targets; installers.

Models: main model (Opus) for the client/engine design and the reconcile logic. `sonnet-worker` for well-specified pieces (contract.rs port + tests, Svelte components, CI yaml). `haiku-scout` only for lookups.

## 7. Decisions (answered 2026-12-02)
- **Q1. Follower trade source: copy the master's next buy (Laravel semantics).** The match is checked on each master `buy`. If the log suffix equals the pattern, the follower copies that contract (`contract.rs`) at its own stake. There are no contract-type or duration settings. The symbol picker becomes the market filter, and its list comes from `active_symbols`. Path in the state machine: `Matched` = "waiting for the master's next buy". In practice the check runs at buy time.
- **Q2.** The master log keeps recording while a follower trade is open. Once the trade settles, the engine re-arms immediately. The next master buy fires a copy if the log suffix matches at that moment.
- **Q3.** Suffix match.
- **Q4.** `Deriv-App-ID` is the owner's PAT app ID, embedded at build time (`DERIV_APP_ID` CI secret → `option_env!`). Users never see it.
- **Q5.** Port all extras:
  - martingale and compound, with safe mode;
  - follow master stake;
  - market/trade-type filter;
  - take-profit and stop-loss, including the stop-loss budget fit;
  - the brief's X wins, Y losses and Z trades limits.
  - Stake is clamped to 0.35 at minimum; the maximum will be a configurable app constant.
- **Q6.** Profit ≤ 0, including ties and refunds, counts as a loss (0).
- **Q7.** One token can serve both roles if the accounts differ. Accounts are picked per role.
- **Q8.** After a master gap, backfill the outcomes from `profit_table` (`date_from` = last seen sell, `sort ASC`), append them in order, and dedupe on `contract_id`. A missed master **buy** is never copied late.
- `GET /accounts` shape confirmed on a live demo account on 2026-12-02 (see the analysis).
