# Shadowtrade (Deriv pattern copy trader): plan

> Status: **built through M7; updated 2026-12-04 for per-match copies (Wait Finish / Just Follow), pause and resume, and the Shadowtrade rename. Open: the manual demo run.**
> The brief names this file. It replaces the usual `plans/` location. `plans/` will still be gitignored at `git init` (M1).
> Read `docs/LARAVEL_ANALYSIS.md` first.

## 1. Goal
A Tauri 2 + Rust desktop app for Linux and Windows. It watches a **master** Deriv account and records each settled master contract as 1 (win) or 0 (loss). When the log's suffix matches the user's pattern, the app places **exactly one** trade on the **follower** account per match, tracks it to settlement, and repeats until Stop or an auto-stop limit. The pattern is optional (`pattern_enabled`); with it off, every master buy is a match. The app talks only to Deriv.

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

- **One actor owns the session state.** Each Deriv client task forwards its `ClientEvent`s (`Connecting`, `Connected`, `Disconnected`, `Message`, `Fatal`) into one `mpsc` channel as runner `Input::Client(role, event)`, and the requests the engine spawns report back through the same channel as other `Input` variants (`MasterContract`, `BuyDone`, `Reconciled`, …). The engine is the only writer of state, so no locks guard trading decisions.
- Each **client task** keeps one socket and handles:
  - a `req_id` counter and a `HashMap<req_id, oneshot::Sender>` for request and response;
  - subscription routing by `msg_type` and `subscription.id`;
  - a ping every 30 s, with a reconnect if no pong comes within 10 s;
  - backoff of `min(300, 5·2^(n−1))` s with jitter, copied from Laravel. M2 may start it at 1 s, since a desktop app has one user;
  - a fresh OTP on each reconnect, then a re-subscribe;
  - stopping the session on a 401 (token rejected).
- Rate limiting: a token bucket per socket for the trade bucket. `RateLimit` errors back off. See the analysis: sources disagree, and the app's volume is low either way.

### State machine (engine/session.rs)
The session has a state, and each match has its own **slot**:
```
session:  Armed ◀──pause / resume──▶ Paused            (Resume clears the log)
            │
            └─ master buy, pattern matches (or is off), a slot is free, limits reserved ─▶ new slot
            limit hit or Stop ─▶ Stopping (no new slots) ─last slot gone─▶ Stopped(reason)

slot:     BuySent ──buy ack──▶ Open ──POC is_sold──▶ Settled (slot removed)
             │ socket lost / timeout, no ack   ▲
             ▼                                 │ contract found
          BuyUnknown ──reconcile───────────────┘   (not found ▶ buyFailed, slot removed)
```
`SessionState` is `Armed | Paused | Stopped(reason)`. Stopping is not a variant: it is "a limit was hit or Stop was asked, and slots are still open".
- **Follow mode** (Q2): Wait Finish allows 1 slot. Just Follow allows `max_open_trades` slots (1 to 10, default 3).
- **Limits are reserved at placement**, so open copies can never overshoot them:
  - stop-loss budget = `stop_loss + profit − Σ open stakes`; the stake is fitted to it;
  - a copy is placed only if `trades + open < max_trades` and `losses + open < max_losses`;
  - take-profit and max wins count **settled** trades only.
- When a limit is reached, the session moves to Stopping: nothing new is copied, open copies finish, and the **first** limit's stop reason is kept.
- Martingale or compound with Just Follow is a validation error when the stake really follows results (stakes depend on the previous result, which is unknown while several copies are open): not safe mode, not the master's stake, multiplier above 1, and martingale or compound steps above 0 (`StakeSettings::depends_on_results`; the form's lock uses the same condition).
- **Pause**: the master log keeps recording and open copies keep tracking; nothing new is copied. **Resume** clears the log. Outcomes still queued from the pause are kept out of the log (`mute_queued`) but are still written to the DB.

Never-duplicate rules (decided; they now hold per match):
1. Each match gets a `match_id` (a random `u64` written as 16 hex digits) and its own slot. The `match_events` row is written as `buy_sent`, with `match_id UNIQUE`, **before** the `buy` goes out. The slot is created and the log is cleared before the order is sent, so one match can only ever buy once.
2. If the follower socket drops between `buy` and its response, **or the request times out**, the slot becomes `BuyUnknown`. The client still delivers a late `buy` response as a stream message, and reconcile uses it. After reconnecting, the engine reconciles:
   - from the follower `transaction` stream (subscribed all session as a second confirmation path). A stream buy goes to the **oldest** compatible `BuyUnknown` copy (symbol, contract type, stake), and is ignored while an identical `BuySent` copy is still waiting for its own answer;
   - else from `portfolio` / `profit_table` since `sent_at`, matching on symbol, contract type and stake.
   - Reconciles run **one at a time**, from a queue. A contract claimed by another match in the meantime is searched for again, never failed.
   - If no contract is found, the match is marked `buy_failed`. **No automatic rebuy, ever.**
3. Open follower contract plus disconnect: on reconnect, call `proposal_open_contract {contract_id, subscribe:1}` for every open copy. Never buy again. Per-contract POC subscriptions are tracked by the engine, not by the client's persistent subscription list, which is re-sent on every reconnect.
4. A master sell with an unknown buy price (the contract opened before Start or during a gap) triggers a POC fetch by `contract_id`, so the outcome is still logged. Laravel dropped these outcomes.
5. Master trades **placed** during a master disconnect are not copied late (Laravel rule). Outcomes from the gap: Q8.
6. **Outcome order (M4).** A `NeedsContract` fetch, or a gap backfill, can resolve after later sells. Hold later outcomes until it lands, or order them by sell time, so `10` never becomes `01` in the log.
7. **Unverified POC fields (M4).** The contract parser relies on `tick_count`, `shortcode`, `barrier`, `high_barrier`/`low_barrier`, `duration`/`duration_unit` and `date_start`/`date_expiry`, none of which the live POC example showed. On the first demo master buy, log the POC field names and types (no values). If every Rise/Fall copy is rejected as "not provably Rise/Fall", check whether the new API gives Higher/Lower their own `HIGHER`/`LOWER` types.

Known differences from Laravel (M3):
- A follower buy that fails after a match still leaves the log cleared, because the brief says to clear on match. Laravel moved its offset only after a successful buy.
- The `RF` filter group covers `CALL`/`PUT` only, not `CALLE`/`PUTE`, the same as Laravel.
- **Wait-for-loss was dropped** (2026-12-03, user decision). Use an all-zero pattern (e.g. `000`) to require losses in a row. The pattern is now optional, but this is still the way to ask for a losing streak.
- Copies are tracked per match, so Just Follow can hold several open at once. Laravel allowed one.
- Limits are reserved at placement (open copies count towards max trades, max losses and the stop-loss budget), where Laravel checked settled results only.
- Resume clears the log, so outcomes recorded during a pause never trigger a copy. Laravel has no pause.
- Martingale and compound are locked to Wait Finish whenever they would change the stake. Just Follow with either is then a validation error.
- Once the stop-loss budget left is below the 0.35 minimum stake, the session stops instead of staying armed forever.

### Shutdown
- Stop: no new matches. Open follower contracts keep their POC subscriptions until they settle, and the UI shows "finishing N open trades". A stop caused by a limit emits `SessionStopped` when the last copy settles. A connection lost for good (`ConnectionLost`) ends the session at once and also emits `SessionStopped`.
- Window close while a session runs: a dialog offers "Keep running", "Close now" (only while a trade is open; the contract settles on Deriv and the history fills on next launch) and "Stop and close after they settle" ("Stop and close" when no trade is open).
- On next launch, rows still marked `open` or `buy_sent` are re-checked with POC or reconciliation.

## 4. Module layout
```
src-tauri/src/
  lib.rs, main.rs          Tauri setup, plugins (store, single-instance), tracing, command and event registration
  commands.rs              app_info, connections, save_token, clear_token, list_accounts, select_account, load_settings, start_session, stop_session, pause, resume, dashboard_summary, engine_state, match_history, export_csv, active_symbols, quit_now, stop_and_quit
  events.rs                ConnectionChanged, EngineChanged, MatchChanged, CloseBlocked, SessionStopped (reason + stats; any stop but the user's)
  bridge.rs                engine → Tauri events
  connections.rs, role.rs  master / follower connection state and roles
  recovery.rs              re-check of unfinished rows from past sessions
  logging.rs               rolling log file
  deriv/
    rest.rs                accounts, otp (reqwest + rustls)
    client.rs              socket task: req_id router, subscriptions, ping, reconnect
    messages.rs            typed requests/responses (string-or-number serde helper)
    errors.rs              Deriv code / HTTP → DerivError → user message
    limiter.rs             trade-bucket token bucket + RateLimit cooldown
  engine/
    mod.rs                 module declarations only
    runner.rs              EngineHandle and the actor loop: per-match copies, buy, reconcile queue, POC tracking
    claims.rs              follower contracts tied to a match, shared by the engine and recovery
    pattern.rs             validate ^[01]{1,20}$, suffix match            (pure, tested)
    contract.rs            port of MasterContractParser                   (pure, tested)
    master.rs              port of MasterStreamProcessor outcome logic    (pure, tested)
    outcomes.rs            ordered outcome queue (holds, backfill, mute on Resume)
    filter.rs              market / trade-type filter
    stake.rs               stake, martingale, compound, stop-loss fit
    session.rs             session state, slots, limits, validation        (pure, tested)
  store/
    db.rs                  rusqlite bundled, migrations (user_version), history and dashboard queries
    settings.rs            non-secret settings (tauri-plugin-store)
    secrets.rs             keyring: service "com.sntaks.derivcopytrader", users "master" / "follower"
src/                       Svelte 5 + TS + Tailwind v4
src-tauri/tests/           tokio WS mock (mock_deriv/): otp, buy, POC settle, drop mid-contract, RateLimit
.github/workflows/build.yml  tauri-action, ubuntu-22.04 + windows-latest
```
The display name is **Shadowtrade**. The bundle identifier and the keyring service stay `com.sntaks.derivcopytrader`, so saved tokens and the app data dir survive the rename. The WiX `upgradeCode` is pinned to its pre-rename value so an MSI upgrade still finds the old install. An NSIS install of the old name sits side by side with the new one. The renamed `productName` may also change the Linux `.deb` package name, so a `.deb` of the old name may install beside the new one too (unverified: not checked against tauri-bundler).

### SQLite schema (v2)
File: `<app data dir>/history.sqlite3`. WAL with `synchronous = FULL`, so the row written before a buy survives a power cut. Migrations are numbered by `PRAGMA user_version`.
- `sessions(id, started_at, ended_at, stop_reason, pattern, master_account, follower_account, currency, settings_json)`. On launch, a session with no `ended_at` (crash or forced close) is closed with `stop_reason = appClosed`.
- `master_outcomes(id, session_id, contract_id, win, recorded_at)`, `UNIQUE(session_id, contract_id)`. Written in log order.
- `match_events(id, match_id UNIQUE, session_id, matched_at, master_contract_id, follower_contract_id UNIQUE, symbol, contract_type, log_snapshot, pattern, stake, status, profit, message, updated_at)`
  - v2 adds `payout`, `duration`, `duration_unit`, `barrier` and `longcode` (all nullable; older rows keep NULL).
  - `status`: `buySent | buyUnknown | open | won | lost | buyFailed` (the `MatchStatus` serde names).
  - Times are Unix milliseconds.

### Recovery of unfinished trades (M6)
When the follower connects, rows still `buySent`, `buyUnknown` or `open` from **ended** sessions on **the same follower account** are looked up again. Recovery only reads; it never buys or sells.
- No contract id: search `portfolio`, then `profit_table`, using the same matcher as the engine's reconcile (symbol, type, stake, bought after the match), skipping contracts already tied to another match. If found, the row becomes `open`. If not, it becomes `buyFailed` ("app closed before Deriv confirmed this buy").
- A live buy of the running session with the same symbol, type and stake that is still unresolved (registered in the shared `Claims` before it is sent) makes recovery defer that row untouched until the next follower connect: the contract found may be the live buy's own. If saving a tied row fails, its claim is released.
- With a contract id: a one-off `proposal_open_contract`. A sold contract settles the row (profit ≤ 0 is a loss). An unsold one is checked again after its `date_expiry` (at most every 30 s) while the app runs, or on the next launch.
- Rows of another follower account are left untouched until that account is connected again.

## 5. Reuse analysis
| Area | Approach | Reason |
|---|---|---|
| Contract copy rules (`MasterContractParser`) | **Reuse (port 1:1)** | Already handles Rise/Fall vs Higher/Lower, relative barriers and the duration fallbacks; port its tests too. |
| Pattern match, filter (`CopySetting`) | Reuse (port) | Same suffix semantics. "Clear the log" replaces the offset counter. |
| Outcome rule (`MasterStreamProcessor`) | Reuse + extend | Adds the POC fallback for an unknown buy price. |
| Stake / martingale / compound / TP-SL (`CopyTradeJob`) | Reuse what Q5 keeps | Pure functions in `session.rs`. |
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
- **Q1. Follower trade source: copy the master's next buy (Laravel semantics).** The match is checked on each master `buy`. If the log suffix equals the pattern, the follower copies that contract (`contract.rs`) at its own stake. There are no contract-type or duration settings. The symbol picker becomes the market filter, and its list comes from `active_symbols`. The check runs at buy time: a match creates a slot, and there is no separate "matched" state.
- **Q2. Follow mode: Wait Finish or Just Follow** (replaces the original "one trade at a time"). The master log keeps recording while follower trades are open.
  - **Wait Finish**: one open copy. Once it settles, the next master buy fires a copy if the log suffix matches at that moment.
  - **Just Follow**: up to `max_open_trades` (1 to 10, default 3) open copies, each with its own slot. Martingale and compound are not allowed with it.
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
