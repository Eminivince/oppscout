use anyhow::{anyhow, Context, Result};
use axum::{extract::Query, http::StatusCode, response::IntoResponse, routing::get, Json, Router};
use chrono::{Duration as ChronoDuration, NaiveDateTime, Utc};
use clap::{Parser, Subcommand};
use dotenvy::dotenv;
use reqwest::Client;
use scraper::{ElementRef, Html, Selector};
use serde::{Deserialize, Serialize};
use serde_yaml::from_str;
use sqlx::{sqlite::SqlitePoolOptions, Pool, Sqlite};
use std::{fs, net::SocketAddr, time::Duration};
use tokio::time::sleep;
use tracing::{error, info};
use tracing_subscriber::EnvFilter;
use url::Url;

#[derive(Parser, Debug)]
#[command(name = "oppscout", about = "Job/Grant/RFP aggregator")]
struct Cli {
    /// SQLite path, e.g. ./oppscout.db
    #[arg(long, default_value = "./oppscout.db")]
    db: String,

    /// Config YAML path
    #[arg(long, default_value = "./config/sites.yml")]
    config: String,

    /// Log level, e.g. info,debug
    #[arg(long, default_value = "info")]
    log: String,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Run one crawl pass over all configured sites
    Crawl,
    /// Serve a tiny JSON API for browsing items
    Serve {
        #[arg(long, default_value = "3000")]
        port: u16,
    },
    /// Generate an AI-written report file using OpenRouter
    Report {
        /// Days back to include
        #[arg(long, default_value_t = 7)]
        since_days: i64,
        /// Max items to send to the model
        #[arg(long, default_value_t = 150)]
        limit: i64,
        /// Model id, e.g. openai/gpt-4o-mini or openrouter/auto
        #[arg(long)]
        model: String,
        /// Output path (markdown)
        #[arg(long, default_value = "./report.md")]
        out: String,
    },
}

#[derive(Debug, Deserialize)]
struct Config {
    sites: Vec<Site>,
}

#[derive(Debug, Deserialize, Clone)]
struct Site {
    name: String,
    url: String,
    list_selector: String,
    title_selector: String,
    link_selector: String,
    #[serde(default)]
    date_selector: Option<String>,
    #[serde(default)]
    keywords: Option<Vec<String>>,
    #[serde(default)]
    interval_minutes: Option<u64>,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
struct Item {
    id: i64,
    source_name: String,
    source_url: String,
    title: String,
    url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    published_at: Option<NaiveDateTime>,
    first_seen_at: NaiveDateTime,
    last_seen_at: NaiveDateTime,
}

#[tokio::main]
async fn main() -> Result<()> {
    dotenv().ok();
    let cli = Cli::parse();
    std::env::set_var("RUST_LOG", cli.log.clone());
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .init();

    // DB init
    let pool = SqlitePoolOptions::new()
        .max_connections(5)
        .connect(&format!("sqlite://{}", cli.db))
        .await
        .context("connecting to sqlite")?;
    run_migrations(&pool).await?;

    match cli.cmd {
        Cmd::Crawl => {
            let cfg = load_config(&cli.config)?;
            crawl_all(&pool, &cfg).await?;
        }
        Cmd::Serve { port } => {
            let app = api_router(pool.clone());
            let addr: SocketAddr = ([0, 0, 0, 0], port).into();
            info!("API listening on http://{}", addr);
            axum::serve(tokio::net::TcpListener::bind(addr).await?, app).await?;
        }
        Cmd::Report {
            since_days,
            limit,
            model,
            out,
        } => {
            generate_report(&pool, since_days, limit, &model, &out).await?;
            println!("Wrote report to {}", out);
        }
    }
    Ok(())
}

fn load_config(path: &str) -> Result<Config> {
    let s = fs::read_to_string(path).context("reading config")?;
    let cfg: Config = from_str(&s).context("parsing YAML")?;
    Ok(cfg)
}

async fn run_migrations(pool: &Pool<Sqlite>) -> Result<()> {
    let sql =
        fs::read_to_string("./migrations/01_init.sql").context("read migrations/01_init.sql")?;
    sqlx::query(&sql).execute(pool).await?;
    Ok(())
}

async fn crawl_all(pool: &Pool<Sqlite>, cfg: &Config) -> Result<()> {
    let client = Client::builder()
        .user_agent("oppscout/0.1 (+https://example.local)")
        .build()?;

    for site in &cfg.sites {
        info!("Crawling: {} ({})", site.name, site.url);
        if let Err(e) = crawl_site(pool, &client, site.clone()).await {
            error!("Error crawling {}: {:?}", site.name, e);
        }
        sleep(Duration::from_millis(600)).await; // be polite
    }
    Ok(())
}

fn text_of(node: ElementRef) -> String {
    node.text().collect::<String>().trim().to_string()
}
fn href_of(node: &ElementRef) -> Option<String> {
    node.value().attr("href").map(|s| s.to_string())
}

async fn crawl_site(pool: &Pool<Sqlite>, client: &Client, site: Site) -> Result<()> {
    let resp = client.get(&site.url).send().await?.error_for_status()?;
    let base = Url::parse(&site.url).context("parse base url")?;
    let body = resp.text().await?;
    let doc = Html::parse_document(&body);

    let list_sel = Selector::parse(&site.list_selector)
        .map_err(|_| anyhow!("Bad list_selector for {}", site.name))?;

    let title_sel = if site.title_selector.trim() == ":self" {
        None
    } else {
        Some(
            Selector::parse(&site.title_selector)
                .map_err(|_| anyhow!("Bad title_selector for {}", site.name))?,
        )
    };

    let link_sel = if site.link_selector.trim() == ":self" {
        None
    } else {
        Some(
            Selector::parse(&site.link_selector)
                .map_err(|_| anyhow!("Bad link_selector for {}", site.name))?,
        )
    };

    let date_sel = if let Some(ds) = &site.date_selector {
        Some(Selector::parse(ds).map_err(|_| anyhow!("Bad date_selector"))?)
    } else {
        None
    };

    let matching_elements: Vec<_> = doc.select(&list_sel).collect();
    info!(
        "Found {} matching elements for selector '{}'",
        matching_elements.len(),
        site.list_selector
    );

    for li in matching_elements {
        let title = if site.title_selector.trim() == ":self" {
            let t = text_of(li.clone());
            if t.is_empty() {
                "Untitled".to_string()
            } else {
                t
            }
        } else {
            li.select(title_sel.as_ref().unwrap())
                .next()
                .map(|el| text_of(el))
                .unwrap_or_else(|| "Untitled".into())
        };

        let url = if site.link_selector.trim() == ":self" {
            if let Some(h) = href_of(&li) {
                base.join(&h).map(|u| u.to_string()).unwrap_or(h)
            } else {
                "#".into()
            }
        } else {
            let link_el = li.select(link_sel.as_ref().unwrap()).next();
            let h = link_el.and_then(|n| n.value().attr("href")).unwrap_or("#");
            base.join(h)
                .map(|u| u.to_string())
                .unwrap_or_else(|_| h.to_string())
        };

        let _published_at = date_sel
            .as_ref()
            .and_then(|ds| {
                li.select(ds)
                    .next()
                    .map(|n| n.text().collect::<String>().trim().to_string())
            })
            .and_then(|_raw| {
                // Add a per-site parser here if needed.
                None::<NaiveDateTime>
            });

        if let Some(keys) = &site.keywords {
            if !keys.is_empty() {
                let t = title.to_lowercase();
                if !keys.iter().any(|k| t.contains(&k.to_lowercase())) {
                    info!(
                        "Skipping item '{}' - doesn't match keywords {:?}",
                        title, keys
                    );
                    continue;
                }
            }
        }

        info!("Inserting item: '{}' from {}", title, url);
        upsert_item(pool, &site.name, &site.url, &title, &url, None).await?;
    }
    Ok(())
}

async fn upsert_item(
    pool: &Pool<Sqlite>,
    source_name: &str,
    source_url: &str,
    title: &str,
    url: &str,
    published_at: Option<NaiveDateTime>,
) -> Result<()> {
    let insert = sqlx::query!(
        r#"
        INSERT OR IGNORE INTO items (source_name, source_url, title, url, published_at)
        VALUES (?1, ?2, ?3, ?4, ?5)
        "#,
        source_name,
        source_url,
        title,
        url,
        published_at
    )
    .execute(pool)
    .await?;

    if insert.rows_affected() == 0 {
        sqlx::query!(
            r#"
            UPDATE items
               SET title = ?1,
                   last_seen_at = datetime('now')
             WHERE url = ?2
            "#,
            title,
            url
        )
        .execute(pool)
        .await?;
    }
    Ok(())
}

/* -------------------- API -------------------- */

#[derive(Debug, Deserialize)]
struct ListParams {
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    since_days: Option<i64>,
    #[serde(default)]
    limit: Option<i64>,
}

fn api_router(pool: Pool<Sqlite>) -> Router {
    Router::new().route(
        "/items",
        get({
            let pool = pool.clone();
            move |qp| list_items_handler(qp, pool)
        }),
    )
}

async fn list_items_handler(
    Query(params): Query<ListParams>,
    pool: Pool<Sqlite>,
) -> impl IntoResponse {
    let mut sql = "SELECT id, source_name, source_url, title, url, published_at, first_seen_at, last_seen_at FROM items".to_string();
    let mut clauses: Vec<String> = vec![];
    let mut binds: Vec<String> = vec![];

    if let Some(q) = &params.q {
        clauses.push("title LIKE ?".into());
        binds.push(format!("%{}%", q));
    }
    if let Some(days) = params.since_days {
        let since = (Utc::now() - ChronoDuration::days(days)).naive_utc();
        clauses.push("last_seen_at >= ?".into());
        binds.push(since.to_string());
    }
    if !clauses.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&clauses.join(" AND "));
    }
    sql.push_str(" ORDER BY last_seen_at DESC");
    let limit = params.limit.unwrap_or(50).clamp(1, 500);
    sql.push_str(&format!(" LIMIT {}", limit));

    let mut q = sqlx::query_as::<_, Item>(&sql);
    for b in binds {
        q = q.bind(b);
    }

    match q.fetch_all(&pool).await {
        Ok(items) => (StatusCode::OK, Json(items)).into_response(),
        Err(e) => {
            error!("list_items error: {:?}", e);
            (StatusCode::INTERNAL_SERVER_ERROR, "error").into_response()
        }
    }
}

/* --------------- REPORT (OpenRouter) ---------------- */

#[derive(Serialize)]
struct ORMessage {
    role: String,
    content: String,
}

#[derive(Serialize)]
struct ORRequest {
    model: String,
    messages: Vec<ORMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
}

#[derive(Deserialize)]
struct ORChoiceMessage {
    content: String,
}

#[derive(Deserialize)]
struct ORChoice {
    message: ORChoiceMessage,
}

#[derive(Deserialize)]
struct ORResponse {
    choices: Vec<ORChoice>,
}

async fn generate_report(
    pool: &Pool<Sqlite>,
    since_days: i64,
    limit: i64,
    model: &str,
    out: &str,
) -> Result<()> {
    // 1) Pull recent items
    let since = (Utc::now() - ChronoDuration::days(since_days)).naive_utc();
    let rows: Vec<Item> = sqlx::query_as::<_, Item>(
        r#"
        SELECT id, source_name, source_url, title, url, published_at, first_seen_at, last_seen_at
          FROM items
         WHERE last_seen_at >= ?
         ORDER BY last_seen_at DESC
         LIMIT ?
        "#,
    )
    .bind(since)
    .bind(limit)
    .fetch_all(pool)
    .await?;

    // 2) Prepare prompt
    let mut bullet_lines = String::new();
    for it in &rows {
        bullet_lines.push_str(&format!(
            "- [{}]({}) — {} ({})\n",
            it.title.replace('[', "\\[").replace(']', "\\]"),
            it.url,
            it.source_name,
            it.last_seen_at
        ));
    }

    let system = "You produce concise, actionable job/grant/RFP digests for busy readers. Keep it structured, in Markdown.";
    let user_prompt = format!(
        r#"Create a short digest of the following items for a weekly update.
Audience: tech policy / privacy / engineering audience in Africa.
Output format (Markdown):
1) Title: "Opportunities Digest — last {since} days ({count} items)"
2) 4–6 bullet "highlights" (concise, grouped by theme if possible)
3) A table with columns: Role/Opportunity | Source | Link
4) A closing line with 1–2 trends you notice

Items:
{items}
"#,
        since = since_days,
        count = rows.len(),
        items = bullet_lines
    );

    // 3) Call OpenRouter
    let key =
        std::env::var("OPENROUTER_API_KEY").map_err(|_| anyhow!("OPENROUTER_API_KEY not set"))?;

    let client = Client::builder().build()?;
    let req = ORRequest {
        model: model.to_string(),
        messages: vec![
            ORMessage {
                role: "system".into(),
                content: system.into(),
            },
            ORMessage {
                role: "user".into(),
                content: user_prompt,
            },
        ],
        temperature: Some(0.2),
    };

    let mut builder = client
        .post("https://openrouter.ai/api/v1/chat/completions")
        .bearer_auth(key)
        .header("Content-Type", "application/json");

    if let Ok(r) = std::env::var("OPENROUTER_HTTP_REFERER") {
        builder = builder.header("HTTP-Referer", r);
    }
    if let Ok(t) = std::env::var("OPENROUTER_TITLE") {
        builder = builder.header("X-Title", t);
    }

    let resp = builder.json(&req).send().await?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(anyhow!("OpenRouter error {}: {}", status, body));
    }
    let data: ORResponse = resp.json().await?;
    let content = data
        .choices
        .get(0)
        .map(|c| c.message.content.clone())
        .unwrap_or_else(|| "No content returned.".to_string());

    // 4) Write output file (+ an extras CSV for convenience)
    fs::write(out, content)?;

    // also write a CSV snapshot for non-AI use
    let mut csv = String::from("title,source_name,url,last_seen_at\n");
    for it in &rows {
        csv.push_str(&format!(
            "\"{}\",\"{}\",\"{}\",\"{}\"\n",
            it.title.replace('"', "\""),
            it.source_name.replace('"', "\""),
            it.url.replace('"', "\""),
            it.last_seen_at
        ));
    }
    let csv_path = if out.ends_with(".md") {
        out.trim_end_matches(".md").to_string() + ".csv"
    } else {
        out.to_string() + ".csv"
    };
    fs::write(&csv_path, csv)?;

    Ok(())
}
