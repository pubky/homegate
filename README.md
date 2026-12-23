# Homegate

A backend service to gatekeep [Pubky Homeserver](https://github.com/pubky/pubky-homeserver/) signups.

The Pubky social media app uses Homegate to gatekeep signups. Check out https://pubky.app/onboarding/human (use a private browser window if you have an active session).

This service depends on

- [Prelude](https://docs.prelude.so/) as a SMS service provider.
- [PhoenixD](https://github.com/ACINQ/phoenixd) As a Lightning Payment provider.
- Google JWKS for Google ID token verification.
- Apple JWKS for Sign in with Apple ID token verification.

# Configuration

Homegate is configured via a TOML file. Copy `config.toml.example` to `~/.homegate/config.toml` and fill in the required values. Use `--data-dir` to specify a different data directory (defaults to `~/.homegate/`).

The `database_url` field must point to an existing PostgreSQL database, e.g.:

```toml
database_url = "postgres://postgres:postgres@localhost:5432/pubky_homegate"
```

Verification routes are **optional** — include an `[sms_verification]`, `[ln_verification]`, `[ip_verification]`, `[google_verification]`, or `[apple_verification]` section to enable each one. Omitting a section disables that route entirely.

See `config.toml.example` for the full list of options and defaults.

# Usage

```
cargo run
# Or with a custom data directory:
cargo run -- --data-dir /path/to/data
```

### **Warning**
This code generates a secret which is written to local disk at `~/.homegate/pepper.txt`.

If this value is lost then you lose the ability to match phone numbers which have been already verified to phone numbers of new verification requests - this is turn means that the verification limits will not be enforced.

## Data retention

Homegate stores one row per SMS, IP, Google and Apple verification so that it can enforce the weekly and annual limits. A row holds a secret-peppered Argon2id hash of the identifier (phone number, IP address, or Google/Apple issuer and subject) and timestamps; the raw identifier is never stored. An SMS row also holds the session's status and, while the session is pending, its Prelude verification ID. A Lightning row holds the invoice's payment hash and amount.

Signup codes are not stored, except for a paid Lightning verification, where the client fetches the code by polling. The homeserver records which user redeemed each signup code, so a stored code would link the hashed identifier to that user's public key.

A background task deletes rows on startup and then every hour:

| Rows | Deleted |
|---|---|
| Verified SMS sessions | 365 days after verification |
| Pending or failed SMS sessions | 7 days after they were created or failed |
| IP, Google and Apple verifications | 365 days after creation |
| Paid Lightning verifications, including the signup code | 7 days after payment |

365 days is the annual limit's window: deleting a row earlier would stop the limit from counting it. The Prelude verification ID of an SMS session is cleared as soon as the session is verified or fails. Unpaid Lightning verifications hold no signup code and are kept, so an invoice paid while homegate was down is still honoured.

The policy lives in `src/shared/data_retention.rs`.

## Overload protection

Identifiers are hashed with Argon2id, which deliberately takes around 100 ms of CPU and 19 MiB of memory per hash. Hashing runs on Tokio's blocking thread pool, at most one hash per CPU at a time (set `max_concurrent_hashes` in `config.toml` to change this, e.g. in a container without a CPU limit, where every host CPU counts). When every slot is taken, SMS, IP and Google verification answer `503` with `Retry-After: 1` straight away instead of queueing the work.

Every request has a 30 second time limit (`503 request_timeout`), and request bodies are limited to 64 KiB. Calls to the homeserver admin API, Prelude, Google's and Apple's JWKS endpoints and the PhoenixD REST API time out after 10 seconds, so a stuck dependency fails the request cleanly well before that limit.

## SMS Verification

We use [Prelude](https://docs.prelude.so/) for SMS verification. Keep in mind that each phone number:
- Has a maximum of 10 verifications.
- Has a single pending verification at a time. Multiple `send_code` calls reuse the existing session.

## Lightning Payment Verification

We use [phoenixd](https://github.com/ACINQ/phoenixd) for Lightning Payment verifications.

## IP Verification

A low-friction alternative to SMS/LN verification. A client POSTs to `/ip_verification` and receives a signup code if their IP has not exceeded the configured weekly/annual limits.

IP-based rate limiting is inherently easy to circumvent (rotating IPs, VPNs). See `src/ip_verification/mod.rs` for detailed security considerations.

Enabled by adding an `[ip_verification]` section to `config.toml`.

## Google Verification

Server-side Google ID token verification for issuing homeserver signup codes. A client POSTs to `/google_verification` with a `googleIdToken` and receives a signup code if the token is valid and the Google identity has not exceeded the configured weekly/annual limits.

Homegate verifies the token signature against Google's JWKS and validates the expected audience, issuer, expiry, and subject. Rate limiting uses a secret-peppered hash of the verified issuer and subject claims; raw Google IDs and emails are not stored.

Enabled by adding a `[google_verification]` section with `google_client_id` to `config.toml`. The JWKS endpoint defaults to Google's well-known URL; the `HOMEGATE_GOOGLE_JWKS_URL` environment variable overrides it if ever needed (e.g. manual testing against a mock).

## Apple Verification

Server-side Sign in with Apple ID token verification for issuing homeserver signup codes. A client POSTs to `/apple_verification` with an `appleIdToken` and receives a signup code if the token is valid and the Apple identity has not exceeded the configured weekly/annual limits.

Homegate verifies the RS256 token signature against Apple's JWKS and validates the issuer (`https://appleid.apple.com`), that the audience is one of the configured `allowed_audiences`, expiry, that `iat` is not in the future, and the subject. A nonce is not required. Apple users may hide their email, so rate limiting uses a secret-peppered hash of the verified issuer and subject claims only; raw Apple IDs and emails are not stored.

Enabled by adding an `[apple_verification]` section with `allowed_audiences` (the Sign in with Apple Services IDs or bundle IDs of the clients allowed to request signup codes) to `config.toml`. All audiences must belong to the same Apple developer team, because Apple's `sub` is team-scoped and the limits are shared across audiences by `sub`. The JWKS endpoint defaults to Apple's well-known URL; the `HOMEGATE_APPLE_JWKS_URL` environment variable overrides it if ever needed (e.g. manual testing against a mock).

## Metrics

Adding a `[metrics]` section to `config.toml` starts a second listener (default `127.0.0.1:8081`) that serves Prometheus metrics at `/metrics`. Keep it off the public network; only the monitoring stack needs it. In a container, localhost is not reachable from outside: set `listen_socket = "0.0.0.0:8081"` and publish that port only on the private network Prometheus is in, never to the internet. Then add the target to Prometheus:

```yaml
scrape_configs:
  - job_name: homegate
    static_configs:
      - targets: ["homegate:8081"]
```

| Metric | Labels | Meaning |
|---|---|---|
| `homegate_signup_codes_issued_total` | `type` | Signup codes issued per route (`sms`, `lightning`, `ip`, `google`, `apple`) |
| `homegate_verification_started_total` | `type` | SMS codes sent and Lightning invoices created; compare with issued for drop-off |
| `homegate_verification_rejected_total` | `type`, `reason` | Requests refused for a client-attributable reason (rate limits, invalid tokens, wrong codes, ...); see the note below on what it leaves out |
| `homegate_dependency_errors_total` | `dependency` | Failed calls to `homeserver`, `prelude`, `phoenixd`, `google_jwks` or `apple_jwks` |
| `homegate_homeserver_request_duration_seconds` | | Histogram of signup token requests to the homeserver admin API |
| `homegate_http_requests_total` | `route`, `method`, `status` | Every response of the public API, by matched route template (for example `/sms_verification/send_code`; `unmatched` for unknown paths), HTTP method and status code. CORS preflights are not counted |
| `homegate_http_request_duration_seconds` | `route`, `method` | Histogram of time to respond on the public API. `/ln_verification/{id}/await` long-polls for up to 25 seconds by design, so leave it out of latency percentiles |
| `homegate_route_enabled` | `type` | 1 if the route is enabled in config, else 0 |
| `homegate_build_info` | `version` | Always 1; carries the running version |

Counters start at zero on each restart; use `increase()` or `rate()` in Prometheus. Whether an issued code was later redeemed on the homeserver is not visible to homegate; the homeserver's own `signup_count` metric covers that side.

`homegate_verification_rejected_total` is not a complete count of rejected requests. Requests that never reach a route handler are not counted: malformed JSON bodies and phone numbers that fail to parse are rejected by the request extractors with a 4xx, and a Lightning lookup for an unknown verification ID returns 404 without a metric. Phone numbers that Prelude reports as invalid do reach the handler and are counted under `invalid_phone_number`. The Lightning route records no rejections at all, and a missing client address on the IP route (a proxy misconfiguration answered with 400) and database errors are not counted either. Treat the counter as the client-attributable rejections of well-formed requests, and use `homegate_http_requests_total` by `status` for the full picture.

## Adding a New Verification Provider

Each verification method is a self-contained module (`src/<provider>_verification/`) with its own HTTP router, config section, error enum, and database table. Provider routes are registered conditionally in `src/infrastructure/http/server.rs` based on config presence.

The final step of every low-friction provider — atomically rate-limiting a verified identity and issuing a homeserver signup code — is shared. Do not reimplement it: derive a peppered identity hash with `HasherArgon2id` and delegate to `RateLimitedSignupIssuer` (`src/shared/rate_limited_signup_issuer.rs`). Its module documentation contains the step-by-step recipe; `src/google_verification/` is the reference implementation. Give the provider a `SignupType` variant and a `failure_kind()` on its error enum so its issuances and failures show up in the metrics above.

## Running Tests

Tests use the `DATABASE_URL` env var (a `sqlx::test` convention) to provision test database pools. This is separate from the `database_url` field in `config.toml` which is only used at runtime, tests never load `config.toml`.

```bash
# Run all tests
DATABASE_URL=postgres://postgres:postgres@localhost:5432/pubky_homegate?pubky-test=true cargo test

# Run only E2E HTTP tests
DATABASE_URL=postgres://postgres:postgres@localhost:5432/pubky_homegate?pubky-test=true cargo test --lib e2e::
```

### Test Structure

- **Unit Tests**: IP extraction logic (`src/infrastructure/http/extractors/request_origin.rs`)
- **Service Tests**: Business logic and database operations (`src/sms_verification/tests.rs`, `src/ip_verification/tests.rs`, `src/google_verification/tests.rs`, `src/apple_verification/tests.rs`)
- **E2E Tests**: Full HTTP integration tests (`src/e2e/`)
