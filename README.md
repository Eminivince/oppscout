
# OppScout — Jobs/Grants/RFP Aggregator (Rust)

A small, config‑driven crawler that saves opportunities to SQLite, serves a JSON API,
and can generate an AI‑written digest file via **OpenRouter**.

## Features
- Crawl multiple sites defined in `config/sites.yml` (CSS selectors).
- Store items in `oppscout.db` with dedupe and timestamps.
- Serve `GET /items?since_days=7&q=privacy&limit=50`.
- Create an AI summary file with `report` subcommand using OpenRouter.

## Quick start
```bash
# 0) Rust toolchain
# https://rustup.rs

# 1) Clone / unzip, then build
cargo build

# 2) Configure sites first (edit config/sites.yml)

# 3) Run a crawl
RUST_LOG=info cargo run -- crawl

# 4) Serve results at http://localhost:3000/items
RUST_LOG=info cargo run -- serve --port 3000

# 5) AI report (uses OpenRouter)
#   - set your key first: export OPENROUTER_API_KEY=sk-or-v1-...
#   - pick a model from https://openrouter.ai/models (e.g., openai/gpt-4o-mini, qwen/qwen-2.5-7b-instruct, anthropic/claude-3.5-sonnet)
RUST_LOG=info cargo run -- report --since-days 7 --limit 150 --model openrouter/auto --out report.md
```
> If a site is JavaScript‑rendered (e.g., some JobStash listings), start with the provided selectors.
> If your HTML is empty, switch only that site to a headless fetcher later.

## Config format
See `config/sites.yml`. Each site defines a listing URL and selectors.
Use `:self` to say "the list node itself has the text/href".

## Env
Copy `.env.example` to `.env` and set:
```
OPENROUTER_API_KEY=sk-or-v1-...
OPENROUTER_HTTP_REFERER=http://localhost
OPENROUTER_TITLE=OppScout
```

## Database
SQLite at `./oppscout.db`. Migrations in `migrations/01_init.sql` run automatically.

## Notes
- Be polite: the crawler sleeps briefly between sites.
- To add date parsing, implement per‑site logic in `crawl_site`.
- For production, consider robots.txt checks and per‑host rate limiting.
