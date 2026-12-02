# Laravel app analysis (Phase 0)

Source: `/home/sntaks/Projects/laravel/trader` at `94734cf` (2026-12-02).
Deriv docs were checked live at developers.deriv.com on 2026-12-02.

## 1. The most important findings

1. **The Laravel app uses Deriv's *new* API, not the legacy one.** It never sends `authorize` and never connects to `wss://ws.derivws.com/websockets/v3?app_id=…`. The flow is:
   1. REST `GET https://api.derivws.com/trading/v1/options/accounts` with `Authorization: Bearer <PAT>` and `Deriv-App-ID: <PAT app id>`. This lists the token's accounts (demo and real).
   2. REST `POST …/accounts/{account_id}/otp` returns `data.url`, a WebSocket URL with a one-time password, for example `wss://api.derivws.com/trading/v1/options/ws/demo?otp=…`. The OTP is valid for 120 s and works only once.
   3. The app opens that URL. The socket is already authenticated for that **one account**.

   So the brief's "authorize flow" and "re-authorize after reconnect" become **"get a fresh OTP URL, then reconnect"** on every reconnect. One token can hold several accounts, so the app must also ask **which account** each token trades on.
2. **The master is watched, not traded.** The app subscribes to `transaction` on the master account and reacts to trades the master places somewhere else (Deriv's own platform, a bot, and so on).
3. **The follower copies the master's contract.** The Laravel app has no follower contract settings of its own: no contract type, duration or barrier. The follower buys **the master's next contract** (same symbol, type, duration and barrier), at the follower's own stake.
4. **A match fires on a master *buy*, not on a settle.** On each master `buy`, the app checks the pattern against the settled outcomes. If it matches, the follower copies **that buy**. The new brief says "on match → follower places one trade". With copy semantics, that trade can only be the master's *next* buy. This is open question Q1 in `PLAN.md`.
5. **Pattern matching is a suffix match** over the outcomes recorded since the follower's last copy (`CopySetting::matchesPattern`). That is the same as "clear the log after a match", which confirms the brief's assumption.
6. **Symbols are hard-coded, not fetched.** Ten volatility indices plus six forex pairs act as a *filter* on master trades. The app never calls `active_symbols`.

## 2. Deriv API messages actually used

### REST (`https://api.derivws.com`)
| Call | Where | Notes |
|---|---|---|
| `GET /trading/v1/options/accounts` | `DerivApiService::getAccounts`, `checkPat` | Token check plus account list. The app reads `data[].account_id`, `currency` and `status` (`inactive` = closed). The app treats 401 as "token invalid". |
| `POST /trading/v1/options/accounts/{id}/otp` | `DerivApiService::getOtpUrl` | Returns `data.url`. Needs a fresh call on every (re)connect. |
| `POST /trading/v1/options/accounts/{id}/reset-demo-balance` | `resetDemoBalance` | Nice-to-have. |
| `GET /applications/v1/markup-statistics` | admin only | Not needed. |

Headers: `Authorization: Bearer <token>`, `Deriv-App-ID: <id>` (Deriv requires it for PATs and answers 401 "Deriv-App-ID header is required for PAT tokens" without it), and `Accept: application/json`.
Errors come back as `{"errors":[{"status","code","message"}]}`. Codes include `ValidationError`, `Unauthorized`, `AccessDenied`, `AccountNotFound`, `RateLimit` and `InternalServerError`. HTTP 429 or `RateLimit` sends the app into a cooldown that honours `Retry-After`.

### WebSocket (OTP URL, already authenticated)
| Message sent | Where | Response fields read |
|---|---|---|
| `{"transaction":1,"subscribe":1,"req_id":2}` | `MasterListenerJob::listen` | `transaction.action` (`buy`/`sell`), `contract_id`, `amount`, `transaction_id`, `underlying_symbol`. |
| `{"proposal_open_contract":1,"contract_id":N,"req_id":n}` | `MasterStreamProcessor::handleBuy`, `getContractDetails` | `contract_type`, `underlying_symbol`, `duration`/`duration_unit` or `tick_count` or `date_start`/`date_expiry`, `barrier`, `high_barrier`, `low_barrier`, `entry_spot`, `shortcode`, `buy_price`, `sell_price`, `profit`, `is_sold`. |
| `{"proposal":1,"amount","basis":"stake","contract_type","currency","duration","duration_unit","underlying_symbol","barrier"?,"barrier2"?,"req_id":1}` | `DerivApiService::proposalRequest` | `proposal.id` |
| `{"buy":"<proposal id>","price":<stake>,"req_id":2}` | `buyContract` | `buy.contract_id`, `buy.transaction_id` |
| `{"ping":1,"req_id":99}` | listener idle tick (every 30 s of silence) | none |
| `{"balance":1}` | `getBalance` (one-shot, cached) | `balance.balance`, `currency` |
| `{"profit_table":1,"date_from","limit","offset","sort"}` | settlement sweeper | `profit_table.transactions[]` |
| `statement`, `portfolio` | account pages | not needed |

### Checked against the live docs (2026-12-02)
| Item | Laravel | Live docs | Action for Rust |
|---|---|---|---|
| `symbol` field name | `underlying_symbol` | `underlying_symbol` | Same. |
| POC fields the copy parser uses | `tick_count`, `shortcode`, `barrier`, `entry_spot`, `date_start`/`date_expiry`, `underlying_symbol`, `contract_type` | Not shown in the docs' example | **Seen live on 2026-12-03** (demo, 1HZ100V tick contract): all of these are present. `tick_count`, `date_*` and `contract_id` are numbers; `barrier`, `entry_spot`, `buy_price` and `profit` are strings. There is no `duration`/`duration_unit` on a tick contract. Three demo matches were bought and settled. |
| `transaction` barriers | reads `barrier`/`high_barrier`/`low_barrier` as a fallback | **Removed** from `transaction` | Take barriers only from `proposal_open_contract`, as Laravel already prefers. |
| POC numeric fields | casts with `is_numeric` | `buy_price`, `sell_price`, `profit`, `entry_spot`, `bid_price`, `payout` are **strings** (`sell_price` may be null) | Use a serde deserializer that accepts a string or a number. |
| POC `entry_tick` | read as a fallback | renamed `entry_spot` | Use `entry_spot` only. |
| Proposal `barrier`/`barrier2` | sent | Not listed as removed. The comparison page shows no examples. | Keep them, but confirm on a demo account with a digit contract (M4 test). |
| Proposal contract types | `CALL`/`PUT`/`CALLE`/`PUTE`/digits/touch/range | `HIGHER` and `LOWER` added. Spreads, lookbacks and snowball removed. | Keep the Laravel list. Add `HIGHER`/`LOWER` only once tested. |
| `balance` | one-shot | supports `subscribe:1`, returns the OTP account only | **Subscribe** for the live balance chip. |
| `active_symbols` | not used | `{"active_symbols":"brief","contract_type"?:[…]}`, no auth. Fields: `underlying_symbol`, `underlying_symbol_name`, `market`, `submarket`, `exchange_is_open`, `is_trading_suspended`, `pip_size` | New in Rust. |
| WS rate limits | not modelled (the limiter is REST-only) | **Sources disagree.** Today's live read: `proposal`+`proposal_open_contract`+`buy`+`sell` 80/min; `portfolio`+`profit_table`+`statement` 30/min; others 220/min; `ping`/`forget`/`forget_all` exempt. The repo's capture (2026-10-21) says 360/min and 14,400/h for the trade bucket. | This app sends a few messages per master trade, so it is safe under either figure. Add a small per-socket bucket at the lower figure (80/min) plus `RateLimit` backoff. |
| REST rate limits | 300/min and 1000 per 10 min per IP; 80/min per user | same | Only a handful of REST calls per session, so no limiter is needed beyond 429 backoff. |
| Legacy `authorize` | not used | no sunset date published. The Laravel app warns that legacy tokens "no longer work here". | Don't use it. |
| GET accounts response schema | `account_id`, `currency`, `status` | The docs do not render the schema. Seen live on 2026-12-02: `account_id`, `account_type`, `balance`, `currency`, `group`, `status`, **all strings** | Typed in `deriv/rest.rs`; `balance` is parsed from a string. |

## 3. Core business logic

### Master outcome (`MasterStreamProcessor`)
- On `transaction.action == "buy"`: store `abs(amount)` as the buy price under the contract ID (24 h TTL), then send `proposal_open_contract` to get the full contract.
- On `action == "sell"`: `is_win = (sell amount − buy price) > 0`. A tie or refund counts as a **loss (0)**. Push the result onto a 50-item outcome list and increment the total outcome counter. If the buy price is unknown (for example, the buy happened before the listener started), **record no outcome**.
- Every sell clears each follower's "pattern consumed" lock.

### Contract copy (`MasterContractParser`): port as-is to `engine/contract.rs`
- Copyable types: `CALL PUT CALLE PUTE DIGITMATCH DIGITDIFF DIGITOVER DIGITUNDER DIGITEVEN DIGITODD ONETOUCH NOTOUCH EXPIRYRANGE EXPIRYMISS RANGE UPORDOWN`.
- Duration, in order of preference: `duration`+`duration_unit`, then `tick_count` (as `t`), then `date_expiry − date_start` reduced to whole d/h/m or else s.
- Barriers:
  - Digit types need `barrier` (the digit).
  - Touch types use a barrier relative to `entry_spot` (`%+.Nf`).
  - Double-barrier types use `high_barrier` and `low_barrier` relative to `entry_spot`.
  - `CALL`/`PUT` must be **provably Rise/Fall**: the shortcode barrier token must be `S0P`, or the barrier must equal the entry spot. Otherwise the trade is rejected, because Higher/Lower is not copied.
- Anything missing means the trade is skipped, never guessed.

### Pattern and copy decision (`CopyTradeJob`)
On each master buy, for each running follower:
1. `fresh = outcomes since the follower's last copy` (a counter offset; equivalent to clearing the log). The window holds at most 20.
2. `matchesPattern(fresh)` is a suffix match. An empty pattern or pattern off means always copy.
3. Market and trade-type filter (`allowsTrade`).
4. Session limits: take-profit, stop-loss, and max martingale with `if_hit=stop`. When one is hit, set `is_running=false` with a `stop_reason`.
5. `wait_for_loss`: require N trailing master losses, optionally only once (`only_use_1x`).
6. Stake:
   - `follow_master_stake`: use the master's `buy_price`.
   - Otherwise use the base stake.
   - Martingale: `stake × multiplier^level` after `do_martingale_at` consecutive follower losses, capped at `max_martingale`.
   - Compound: the same after consecutive wins, capped at `max_compound`.
   - `safe_mode` turns both off.
   - The stake is clamped to `[0.35, DERIV_MAX_STAKE=1000]`, then fitted to the stop-loss budget (`stop_loss + settled P/L − open stakes`); the trade is skipped if less than 0.35 remains.
7. Claim the "pattern consumed" lock, so one follower copy is placed per match. The lock clears on the next master sell or when the buy fails.

### Follower buy (`PlaceFollowerTradeJob`): idempotency
- Insert a `pending` row first. A unique key on `(user_id, master_contract_id)` makes a duplicate job fail before it reaches Deriv. A unique key on `follower_contract_id` also exists.
- `proposal` → `buy` on a fresh OTP socket. On success: `placed`, store `follower_contract_id`, move the outcome offset (this is the log clear), and schedule settlement at the expected expiry + 3 s. Ticks are estimated at 1 s for `1HZ*` symbols and 2 s for others.
- On failure: `failed` with a reason, and release the pattern lock.

### Settlement (`SettleCopyTradeJob`, `SettleOpenCopyTrades`)
- `proposal_open_contract` by contract ID. When `is_sold == 1`: `profit` (or `sell_price − buy_price`), rounded to 2 dp; `is_win = profit > 0`.
- Retries after 10, 30 and 60 s. A sweeper then reconciles open rows through `profit_table` (`date_from`, `sort ASC`, paging 500).
- Rust replaces the delayed polling with a **`proposal_open_contract` subscription** on the follower socket (Deriv's recommended pattern). One `proposal_open_contract` fetch on reconnect acts as the sweeper.

### Listener reliability (`MasterListenerJob`)
- Reconnect backoff: `min(300, 5·2^(n−1))` s, jittered between half and all of it. A session that lasted at least 60 s resets the failure count.
- Ping after 30 s without reading; answer WS ping frames with pong.
- A 401 from Deriv stops the bot with `deriv_reauth_required`; retrying cannot help.
- **Master trades placed while disconnected are deliberately not copied late.** The app only logs the gap.
- Single-instance guard through a cache mutex. In Rust this becomes `tauri-plugin-single-instance` plus one engine task.

### Error messages already written (reuse the wording)
- `DerivPatConnector::REJECTED_MESSAGE`: "Deriv did not accept this token. Check it and try again — tokens made for Deriv's old API no longer work here."
- "Deriv rate limit reached — try again shortly."
- "Token expired or invalid. Please reconnect your Deriv account."
- PAT connect attempts are limited to 5 per minute.

## 4. Laravel → Rust map

| Laravel | Rust module | Notes |
|---|---|---|
| `Services/DerivApiService.php` (REST part) | `deriv/rest.rs` | `reqwest` + rustls: accounts, OTP. |
| `Services/DerivApiService.php` (WS part), `WebSocketFrameCodec.php` | `deriv/client.rs` | `tokio-tungstenite` handles framing; one long-lived socket per account instead of a socket per call. |
| `Services/DerivRateLimiter.php` | `deriv/limiter.rs` | Small per-socket token bucket for the 80/min trade bucket; 429/`RateLimit` cooldown. |
| `Services/DerivTokenRefresher.php`, `DerivPatConnector.php` | dropped / `store/secrets.rs` | PAT only, no OAuth refresh. The 5-per-minute connect throttle becomes UI debounce. |
| `Exceptions/Deriv*Exception.php` | `deriv/errors.rs` | `thiserror` enum → user message. |
| `Services/MasterStreamProcessor.php` | `engine/master.rs` | Pure state: buy price map, outcome decision; returns the messages to send (keeps the testable design). |
| `Services/MasterContractParser.php` | `engine/contract.rs` | 1:1 port with the same tests. |
| `Models/CopySetting.php::matchesPattern`, `allowsTrade` | `engine/pattern.rs`, `engine/filter.rs` | Pure and unit-tested. |
| `Jobs/CopyTradeJob.php` | `engine/session.rs` | State machine, limits, stake calculation. |
| `Jobs/PlaceFollowerTradeJob.php` | `engine/trader.rs` | Insert the DB row before the buy; unique key on `match_id`. |
| `Jobs/SettleCopyTradeJob.php`, `Console/Commands/SettleOpenCopyTrades.php` | `engine/trader.rs` | POC subscription; POC re-fetch on reconnect. |
| `Jobs/MasterListenerJob.php` | `deriv/client.rs` + `engine/mod.rs` | Backoff, ping, reauth stop. |
| `Console/Commands/EnsureListenersRunning.php`, `RefreshDerivTokens.php` | dropped | Not needed in a single-process desktop app. |
| `Models/CopyTrade.php` (+ `settleFrom`) | `store/db.rs` `follower_trades` table | |
| `Livewire/CopyTrading/Dashboard.php` | Svelte `src/` | Settings form plus validation (stake 0.35–max; pattern `^[01]{1,20}$`; multiplier 1–100; counts 0–50). |
| `Livewire/CopyTrading/MasterOutcomesTicker.php` | Svelte master log tiles | Pushed by `emit` instead of polling. |
| Users, Fortify, admin, markup, Brevo mail, affiliate/OAuth | dropped | No accounts in the desktop app. |
