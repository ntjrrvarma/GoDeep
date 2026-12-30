//! Opt-in Public APIs Hub (`public-apis/public-apis`) catalog, Markdown parser,
//! local `.godeep/public-apis-cache.json` persistence, and SSRF-safe live `GET` prober.
//!
//! Designed for zero token overhead when disabled: when enabled in the GoDeep
//! Marketplace, the ReAct agent gains `search_public_apis` (local sub-ms lookup
//! returning only the top matches) and `probe_api` (HTTPS-only read-only GET
//! returning a capped JSON preview to verify uptime & real response schemas).

use std::collections::BTreeSet;
use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Upstream raw Markdown URL for the MIT-licensed `public-apis/public-apis` index.
pub const PUBLIC_APIS_README_URL: &str =
    "https://raw.githubusercontent.com/public-apis/public-apis/master/README.md";

const PROBE_TIMEOUT_SECS: u64 = 6;
const PROBE_MAX_BYTES: usize = 4096;

/// Single API entry parsed from `public-apis/public-apis`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicApiEntry {
    pub name: String,
    pub description: String,
    pub auth: String,
    pub https: bool,
    pub cors: String,
    pub url: String,
    pub category: String,
}

impl PublicApiEntry {
    /// Returns `true` when the API requires no authentication (`No` / `None` / empty).
    pub fn is_no_auth(&self) -> bool {
        let a = self.auth.trim().to_ascii_lowercase();
        a.is_empty() || a == "no" || a == "none"
    }
}

/// Cached catalog of public APIs persisted under `<workspace>/.godeep/public-apis-cache.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PublicApisCatalog {
    pub source: String,
    pub entries: Vec<PublicApiEntry>,
}

impl PublicApisCatalog {
    pub fn cache_path(workspace_root: &Path) -> PathBuf {
        workspace_root
            .join(".godeep")
            .join("public-apis-cache.json")
    }

    /// Load the cached catalog from disk, falling back to the built-in verified starter set.
    pub fn load_or_starter(workspace_root: &Path) -> Self {
        let path = Self::cache_path(workspace_root);
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(cat) = serde_json::from_str::<Self>(&raw) {
                if !cat.entries.is_empty() {
                    return cat;
                }
            }
        }
        Self {
            source: "builtin-starter".to_string(),
            entries: starter_public_apis(),
        }
    }

    /// Save the catalog to `<workspace>/.godeep/public-apis-cache.json`.
    pub fn save(&self, workspace_root: &Path) -> Result<(), String> {
        let path = Self::cache_path(workspace_root);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create .godeep cache dir: {e}"))?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("failed to serialize public APIs cache: {e}"))?;
        fs::write(&path, json).map_err(|e| format!("failed to write public APIs cache: {e}"))
    }

    /// Fetch the full `public-apis/public-apis` README from GitHub, parse all tables,
    /// and cache locally so subsequent agent & UI searches run offline in <1 ms.
    pub async fn sync_from_github(workspace_root: &Path) -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .user_agent("GoDeep-IDE/1.0")
            .build()
            .map_err(|e| format!("HTTP client error: {e}"))?;

        let resp = client
            .get(PUBLIC_APIS_README_URL)
            .send()
            .await
            .map_err(|e| format!("failed to fetch public-apis README: {e}"))?;

        if !resp.status().is_success() {
            return Err(format!(
                "GitHub returned HTTP {} while fetching public-apis README",
                resp.status()
            ));
        }

        let markdown = resp
            .text()
            .await
            .map_err(|e| format!("failed to read public-apis README body: {e}"))?;

        let entries = parse_public_apis_markdown(&markdown);
        if entries.is_empty() {
            return Err("parsed 0 API entries from public-apis README".to_string());
        }

        let catalog = Self {
            source: PUBLIC_APIS_README_URL.to_string(),
            entries,
        };
        catalog.save(workspace_root)?;
        Ok(catalog)
    }

    /// Return sorted unique category names.
    pub fn categories(&self) -> Vec<String> {
        let set: BTreeSet<String> = self.entries.iter().map(|e| e.category.clone()).collect();
        set.into_iter().collect()
    }

    /// Search entries by keyword, optional category filter, and optional `no_auth_only` toggle.
    pub fn search(
        &self,
        query: &str,
        category: Option<&str>,
        no_auth_only: bool,
        limit: usize,
    ) -> Vec<&PublicApiEntry> {
        let q = query.trim().to_ascii_lowercase();
        let tokens: Vec<&str> = q.split_whitespace().collect();
        let cat_filter = category
            .map(str::trim)
            .filter(|c| !c.is_empty() && !c.eq_ignore_ascii_case("all"))
            .map(str::to_ascii_lowercase);

        let mut scored: Vec<(i32, &PublicApiEntry)> = self
            .entries
            .iter()
            .filter(|e| !no_auth_only || e.is_no_auth())
            .filter(|e| {
                cat_filter
                    .as_ref()
                    .is_none_or(|cf| e.category.to_ascii_lowercase().contains(cf))
            })
            .filter_map(|e| {
                if tokens.is_empty() {
                    let base = if e.is_no_auth() { 10 } else { 0 } + if e.https { 5 } else { 0 };
                    return Some((base, e));
                }
                let name_l = e.name.to_ascii_lowercase();
                let desc_l = e.description.to_ascii_lowercase();
                let cat_l = e.category.to_ascii_lowercase();
                let mut score = 0i32;
                for tok in &tokens {
                    if name_l == *tok {
                        score += 100;
                    } else if name_l.contains(tok) {
                        score += 45;
                    } else if cat_l.contains(tok) {
                        score += 30;
                    } else if desc_l.contains(tok) {
                        score += 20;
                    } else {
                        return None;
                    }
                }
                if e.is_no_auth() {
                    score += 8;
                }
                if e.https {
                    score += 4;
                }
                Some((score, e))
            })
            .collect();

        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
        scored
            .into_iter()
            .take(limit.clamp(1, 30))
            .map(|(_, e)| e)
            .collect()
    }

    /// Format compact search results for ReAct agent tool observations (~200-350 tokens).
    pub fn format_for_agent(&self, matches: &[&PublicApiEntry]) -> String {
        if matches.is_empty() {
            return format!(
                "No matching public APIs found (catalog has {} entries from `{}`). Try broader keywords or disable `no_auth_only`.",
                self.entries.len(),
                self.source
            );
        }
        let mut out = format!(
            "Found {} matching API(s) (catalog: {} total):\n",
            matches.len(),
            self.entries.len()
        );
        for e in matches {
            let auth = if e.is_no_auth() { "No Auth" } else { &e.auth };
            let https = if e.https { "HTTPS" } else { "HTTP" };
            out.push_str(&format!(
                "- **{}** [{}] ({}, {}, CORS: {}) — {} | {}\n",
                e.name, e.category, auth, https, e.cors, e.description, e.url
            ));
        }
        out.push_str(
            "Tip: Call `probe_api` on a candidate HTTPS JSON endpoint before scaffolding code to verify uptime and real JSON field names.",
        );
        out
    }
}

/// Parse `public-apis/public-apis` README Markdown tables into structured entries.
pub fn parse_public_apis_markdown(markdown: &str) -> Vec<PublicApiEntry> {
    let mut entries = Vec::new();
    let mut current_category = String::new();

    for line in markdown.lines() {
        let trimmed = line.trim();
        if let Some(heading) = trimmed.strip_prefix("### ") {
            let cat = heading.trim();
            if !cat.is_empty() && !cat.eq_ignore_ascii_case("index") {
                current_category = cat.to_string();
            }
            continue;
        }

        if current_category.is_empty() || !trimmed.starts_with('|') {
            continue;
        }

        let cols: Vec<&str> = trimmed
            .trim_matches('|')
            .split('|')
            .map(str::trim)
            .collect();
        if cols.len() < 5 {
            continue;
        }
        // Skip header & markdown separator rows
        if cols[0].eq_ignore_ascii_case("API")
            || cols[0].chars().all(|c| c == '-' || c == ':' || c == ' ')
        {
            continue;
        }

        let Some((name, url)) = parse_markdown_link(cols[0]) else {
            continue;
        };
        let description = cols[1].to_string();
        let auth = cols[2].trim_matches('`').trim().to_string();
        let https = cols[3].eq_ignore_ascii_case("yes");
        let cors = cols[4].to_string();

        entries.push(PublicApiEntry {
            name,
            description,
            auth,
            https,
            cors,
            url,
            category: current_category.clone(),
        });
    }

    entries
}

fn parse_markdown_link(cell: &str) -> Option<(String, String)> {
    let start_label = cell.find('[')?;
    let end_label = cell[start_label + 1..].find(']')? + start_label + 1;
    let rest = &cell[end_label + 1..];
    let start_url = rest.find('(')?;
    let end_url = rest[start_url + 1..].find(')')? + start_url + 1;
    let name = cell[start_label + 1..end_label].trim();
    let url = rest[start_url + 1..end_url].trim();
    if name.is_empty() || (!url.starts_with("http://") && !url.starts_with("https://")) {
        return None;
    }
    Some((name.to_string(), url.to_string()))
}

/// Verified high-uptime starter set available immediately offline before first GitHub sync.
pub fn starter_public_apis() -> Vec<PublicApiEntry> {
    let rows = [
        ("Open-Meteo", "Free weather forecasts, historical data, and air quality JSON", "No", true, "Yes", "https://api.open-meteo.com/v1/forecast?latitude=37.77&longitude=-122.42&current_weather=true", "Weather"),
        ("Frankfurter", "Live and historical ECB foreign exchange rates", "No", true, "Yes", "https://api.frankfurter.app/latest?from=USD", "Currency Exchange"),
        ("REST Countries", "Country metadata, currencies, languages, and flags", "No", true, "Yes", "https://restcountries.com/v3.1/name/india", "Geocoding"),
        ("USGS Earthquakes", "Real-time GeoJSON earthquake feeds", "No", true, "Yes", "https://earthquake.usgs.gov/fdsnws/event/1/query?format=geojson&limit=3", "Science & Math"),
        ("NASA Open APIs", "Astronomy Picture of the Day, Mars Rovers, and NEO feeds", "apiKey", true, "Yes", "https://api.nasa.gov/planetary/apod?api_key=DEMO_KEY", "Science & Math"),
        ("CoinGecko", "Cryptocurrency prices and market data", "No", true, "Yes", "https://api.coingecko.com/api/v3/simple/price?ids=bitcoin,ethereum&vs_currencies=usd", "Cryptocurrency"),
        ("Hacker News", "Top/new stories and comment items via Firebase REST", "No", true, "Yes", "https://hacker-news.firebaseio.com/v0/topstories.json", "News"),
        ("Spaceflight News", "Curated spaceflight articles and launch reports", "No", true, "Yes", "https://api.spaceflightnewsapi.net/v4/articles/?limit=3", "News"),
        ("Wikipedia REST", "Article summaries, search, and on-this-day feeds", "No", true, "Yes", "https://en.wikipedia.org/api/rest_v1/page/summary/Rust_(programming_language)", "Open Data"),
        ("Open Library", "Books, authors, ISBN lookups, and cover images", "No", true, "Yes", "https://openlibrary.org/search.json?q=rust+programming&limit=3", "Books"),
        ("DummyJSON", "Realistic fake REST JSON for products, users, and auth testing", "No", true, "Yes", "https://dummyjson.com/products?limit=3", "Test Data"),
        ("httpbin", "HTTP request and response inspection utility", "No", true, "Yes", "https://httpbin.org/get", "Development"),
        ("ipify", "Simple public IPv4/IPv6 lookup", "No", true, "Yes", "https://api.ipify.org?format=json", "Development"),
        ("TVMaze", "TV show search, schedules, and episode guides", "No", true, "Yes", "https://api.tvmaze.com/search/shows?q=silicon+valley", "Entertainment"),
        ("GitHub REST", "Public repos, issues, releases, and user metadata", "OAuth", true, "Yes", "https://api.github.com/repos/rust-lang/rust", "Development"),
        ("crates.io", "Rust crate versions, downloads, and metadata", "No", true, "Yes", "https://crates.io/api/v1/crates/serde", "Development"),
    ];
    rows.into_iter()
        .map(|(name, desc, auth, https, cors, url, cat)| PublicApiEntry {
            name: name.to_string(),
            description: desc.to_string(),
            auth: auth.to_string(),
            https,
            cors: cors.to_string(),
            url: url.to_string(),
            category: cat.to_string(),
        })
        .collect()
}

/// Result of a safe read-only HTTPS `GET` probe against a public API endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiProbeResult {
    pub url: String,
    pub status: u16,
    pub content_type: String,
    pub body_preview: String,
    pub truncated: bool,
}

/// Validate that a probe URL is strictly `https://` and targets a public host (SSRF guard).
pub fn validate_public_https_url(raw: &str) -> Result<reqwest::Url, String> {
    let trimmed = raw.trim();
    let parsed = reqwest::Url::parse(trimmed).map_err(|e| format!("invalid URL `{trimmed}`: {e}"))?;

    if parsed.scheme() != "https" {
        return Err("probe_api only allows `https://` public endpoints".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("probe_api rejects URLs with embedded credentials".to_string());
    }

    let host = parsed
        .host_str()
        .ok_or_else(|| "URL is missing a host".to_string())?
        .trim_matches(|c| c == '[' || c == ']')
        .to_ascii_lowercase();

    if host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host == "metadata.google.internal"
    {
        return Err(format!("probe_api blocked local/internal host `{host}`"));
    }

    if let Ok(ip) = host.parse::<IpAddr>() {
        let forbidden = match ip {
            IpAddr::V4(v4) => {
                v4.is_loopback()
                    || v4.is_private()
                    || v4.is_link_local()
                    || v4.is_unspecified()
                    || v4.is_broadcast()
                    || v4.is_multicast()
            }
            IpAddr::V6(v6) => {
                v6.is_loopback()
                    || v6.is_unspecified()
                    || v6.is_multicast()
                    || (v6.segments()[0] & 0xfe00) == 0xfc00
                    || (v6.segments()[0] & 0xffc0) == 0xfe80
            }
        };
        if forbidden {
            return Err(format!("probe_api blocked non-public IP address `{ip}`"));
        }
    }

    Ok(parsed)
}

/// Perform a safe read-only HTTPS `GET` probe (6s timeout, 4 KB body cap) so the
/// agent or user can verify uptime and inspect real JSON schemas before coding.
pub async fn probe_public_api(raw_url: &str) -> Result<ApiProbeResult, String> {
    let url = validate_public_https_url(raw_url)?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(PROBE_TIMEOUT_SECS))
        .redirect(reqwest::redirect::Policy::limited(3))
        .user_agent("GoDeep-IDE/1.0")
        .build()
        .map_err(|e| format!("failed to build HTTP client: {e}"))?;

    let mut resp = client
        .get(url.clone())
        .header(reqwest::header::ACCEPT, "application/json, text/plain;q=0.8")
        .send()
        .await
        .map_err(|e| format!("request failed: {e}"))?;

    // Guard against redirect-to-localhost SSRF
    validate_public_https_url(resp.url().as_str())?;

    let status = resp.status().as_u16();
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("unknown")
        .to_string();

    let mut buf = Vec::new();
    let mut truncated = false;
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("failed reading response body: {e}"))?
    {
        if buf.len() + chunk.len() > PROBE_MAX_BYTES {
            let remaining = PROBE_MAX_BYTES.saturating_sub(buf.len());
            buf.extend_from_slice(&chunk[..remaining]);
            truncated = true;
            break;
        }
        buf.extend_from_slice(&chunk);
    }

    let raw_text = String::from_utf8_lossy(&buf).to_string();
    let body_preview = if !truncated {
        if let Ok(json_val) = serde_json::from_str::<serde_json::Value>(&raw_text) {
            serde_json::to_string_pretty(&json_val)
                .unwrap_or(raw_text)
                .chars()
                .take(2400)
                .collect()
        } else {
            raw_text.chars().take(2000).collect()
        }
    } else {
        raw_text.chars().take(2000).collect()
    };

    Ok(ApiProbeResult {
        url: url.to_string(),
        status,
        content_type,
        body_preview,
        truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_public_apis_markdown_tables_and_searches() {
        let md = r#"
### Weather
| API | Description | Auth | HTTPS | CORS |
| --- | --- | --- | --- | --- |
| [Open-Meteo](https://open-meteo.com/) | Global weather forecast API | No | Yes | Yes |
| [Weatherbit](https://www.weatherbit.io/) | Weather data | `apiKey` | Yes | Unknown |

### Finance
| API | Description | Auth | HTTPS | CORS |
| --- | --- | --- | --- | --- |
| [Frankfurter](https://www.frankfurter.app/) | Exchange rates | No | Yes | Yes |
"#;
        let entries = parse_public_apis_markdown(md);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].category, "Weather");
        assert!(entries[0].is_no_auth());
        assert!(!entries[1].is_no_auth());
        assert_eq!(entries[1].auth, "apiKey");
        assert_eq!(entries[2].category, "Finance");

        let catalog = PublicApisCatalog {
            source: "test".into(),
            entries,
        };
        let free_weather = catalog.search("weather", Some("Weather"), true, 5);
        assert_eq!(free_weather.len(), 1);
        assert_eq!(free_weather[0].name, "Open-Meteo");
    }

    #[test]
    fn blocks_ssrf_and_non_https_probe_urls() {
        assert!(validate_public_https_url("https://api.frankfurter.app/latest").is_ok());
        assert!(validate_public_https_url("http://api.frankfurter.app/latest").is_err());
        assert!(validate_public_https_url("https://localhost:8080/secret").is_err());
        assert!(validate_public_https_url("https://127.0.0.1/admin").is_err());
        assert!(validate_public_https_url("https://169.254.169.254/latest/meta-data").is_err());
        assert!(validate_public_https_url("https://192.168.1.1/").is_err());
        assert!(validate_public_https_url("https://[::1]/").is_err());
    }
}
