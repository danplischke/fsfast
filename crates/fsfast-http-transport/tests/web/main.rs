//! Group L of docs/phases/http-client-plan.md: web servers and forward proxies
//! that are not ours (nginx, Caddy, nghttpd, Envoy, squid), and curl as a
//! second client against the same servers (L6).
//!
//! Gated on the `FSFAST_TEST_WEB_*` variables:
//! `scripts/test-services.sh start web` and `eval
//! "$(scripts/test-services.sh env web)"`. Every test prints `L<n> ran` or
//! `L<n> skipped` (exit criterion X14); run with `--nocapture` to see them.
//!
//! The client is the one `FSFAST_HTTP_CLIENT` names, so the group is run once
//! with each. No test retries (`max_retries` is 0): what a server's limits do
//! to a request has to be absorbed below the retry policy, or it shows.

mod support;

mod caddy;
mod curl;
mod envoy;
mod nghttpd;
mod nginx;
mod squid;
