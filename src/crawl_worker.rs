//! Qefro Intel Distributed Crawl Mesh over Iroh Gossip for CyberFly Nodes.
//!
//! Architecture & Security:
//! - Subscribes every CyberFly node to two dedicated Iroh Gossip topics:
//!   1. `cyberfly-crawl-jobs-v1-00000000!`    (`TaskOffer` signed by whitelisted Qefro Intel key, and `TaskClaim` from free nodes)
//!   2. `cyberfly-crawl-results-v1-00000!`   (`SubmitTaskBody` signed by whichever free node executed the crawl)
//! - Whitelists ONLY Qefro Intel's Ed25519 coordinator public key (`DEFAULT_QEFRO_COORDINATOR_PUBKEY`
//!   or `CYBERFLY_CRAWL_COORDINATOR_PUBKEYS`). Any non-whitelisted or invalidly signed task is dropped.
//! - Free-node gossip election: busy nodes skip offers; free nodes stagger by deterministic jitter,
//!   broadcast a signed `TaskClaim`, tie-break deterministically, and only ONE free node crawls each task.
//! - Strict SSRF protection on both crawl targets and callback URLs (blocks IP literals, localhost,
//!   RFC1918, CGNAT, cloud metadata, and IPv6 loopback/ULA/link-local).
//! - Winning node broadcasts its Ed25519-signed `SubmitTaskBody` back over `cyberfly-crawl-results-v1`
//!   (and delivers directly to `task.callback_url` if set; gateway nodes also relay gossiped results).

use crate::api_v1::ApiV1State;
use crate::crypto::{validate_timestamp, verify_signature};
use axum::{
    body::Bytes,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use chrono::Utc;
use dashmap::DashMap;
use ed25519_dalek::{Signer, SigningKey};
use futures::stream::{self, StreamExt};
use regex::Regex;
use reqwest::header::{
    HeaderMap, HeaderValue, ACCEPT, ACCEPT_LANGUAGE, UPGRADE_INSECURE_REQUESTS, USER_AGENT,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashSet};
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

pub const CYBERFLY_CRAWL_JOBS_TOPIC_BYTES: [u8; 32] = *b"cyberfly-crawl-jobs-v1-00000000!";
pub const CYBERFLY_CRAWL_RESULTS_TOPIC_BYTES: [u8; 32] = *b"cyberfly-crawl-results-v1-00000!";

pub const DEFAULT_QEFRO_COORDINATOR_PUBKEY: &str =
    "7c54faeb1bc295730a4a38c598fbb6c6bf5352fe3f2403d389bc5851d077fe9a";

const MULTI_PART_TLDS: &[&str] = &[
    "co.uk", "org.uk", "com.au", "co.jp", "co.in", "com.br", "com.cn", "com.sg",
    "co.nz", "co.za", "com.mx", "com.tr", "com.ar", "co.id", "com.my", "com.ph",
    "com.vn", "co.kr", "com.ua", "com.pl", "com.es", "co.il", "com.ng", "com.pk",
];

const IGNORED_EMAIL_DOMAINS: &[&str] = &[
    "example.com", "test.com", "sentry.io", "wixpress.com", "w3.org", "schema.org",
    "googleusercontent.com", "gstatic.com", "googleapis.com",
];

const MAX_CRAWL_BODY_BYTES: usize = 200_000;
const MAX_SPA_JS_FILES: usize = 3;
const MAX_SPA_JS_BYTES: usize = 250_000;
const MAX_SPA_JS_TOTAL_BYTES: usize = 500_000;

struct SpaPatterns {
    root_mount: Regex,
    noscript_js: Regex,
    script_src: Regex,
    modulepreload_hr: Regex,
    modulepreload_rh: Regex,
    strip_noise: Regex,
    tags: Regex,
    ga4_id: Regex,
    legacy_ua_id: Regex,
    aw_id: Regex,
    js_overrides: Vec<(&'static str, Regex)>,
}

fn spa_patterns() -> &'static SpaPatterns {
    static SP: OnceLock<SpaPatterns> = OnceLock::new();
    SP.get_or_init(|| SpaPatterns {
        root_mount: Regex::new(
            r#"(?i)<div[^>]+id=["'](?:root|app|__next|__nuxt|___gatsby|svelte|q-app)["']|<app-root[\s>]|self\.__next_f\.push|__NEXT_DATA__|__NUXT__|__sveltekit_|__remixContext|/_next/static/|/_nuxt/|/_app/immutable/"#,
        )
        .unwrap(),
        noscript_js: Regex::new(
            r#"(?is)<noscript[^>]*>.*?(?:enable javascript|javascript (?:is )?required|without javascript).*?</noscript>"#,
        )
        .unwrap(),
        script_src: Regex::new(r#"(?is)<script[^>]*\bsrc=["']([^"']+)["'][^>]*>"#).unwrap(),
        modulepreload_hr: Regex::new(
            r#"(?is)<link[^>]*\bhref=["']([^"']+)["'][^>]*\brel=["'][^"']*\bmodulepreload\b[^"']*["'][^>]*>"#,
        )
        .unwrap(),
        modulepreload_rh: Regex::new(
            r#"(?is)<link[^>]*\brel=["'][^"']*\bmodulepreload\b[^"']*["'][^>]*\bhref=["']([^"']+)["'][^>]*>"#,
        )
        .unwrap(),
        strip_noise: Regex::new(r#"(?is)<(?:head|script|style|noscript)[^>]*>.*?</(?:head|script|style|noscript)>"#).unwrap(),
        tags: Regex::new(r"(?s)<[^>]+>").unwrap(),
        ga4_id: Regex::new(r"\bG-[A-Z0-9]{8,12}\b").unwrap(),
        legacy_ua_id: Regex::new(r"\bUA-\d{4,10}-\d{1,4}\b").unwrap(),
        aw_id: Regex::new(r"\bAW-\d{8,12}\b").unwrap(),
        js_overrides: vec![
            ("shopify", Regex::new(r"(?i)cdn\.shopify\.com|sdks\.shopifycdn\.com|shopify-checkout-api-token|Shopify\.theme|myshopify\.com").unwrap()),
            ("woocommerce", Regex::new(r"(?i)/wp-content/plugins/woocommerce|wc_add_to_cart_params|woocommerce_params").unwrap()),
            ("magento", Regex::new(r"(?i)Mage\.Cookies|/static/version\d+/frontend|requirejs-config\.js").unwrap()),
            ("prestashop", Regex::new(r"(?i)/modules/ps_|var\s+prestashop\s*=").unwrap()),
            ("opencart", Regex::new(r"(?i)catalog/view/theme|route=common/home|OCSESSID").unwrap()),
            ("bigcommerce", Regex::new(r"(?i)cdn\d+\.bigcommerce\.com").unwrap()),
            ("shopware", Regex::new(r"(?i)sw-csrf-token|/bundles/storefront/").unwrap()),
            ("wordpress", Regex::new(r"(?i)/wp-content/|/wp-includes/|api\.w\.org/").unwrap()),
            ("cloudflare", Regex::new(r"(?i)challenges\.cloudflare\.com").unwrap()),
            ("aws-s3", Regex::new(r#"(?i)s3[^ \x27\x22]*\.amazonaws\.com/"#).unwrap()),
            ("wix", Regex::new(r"(?i)static\.wixstatic\.com|parastorage\.com").unwrap()),
            ("squarespace", Regex::new(r"(?i)static1\.squarespace\.com|squarespace-cdn\.com").unwrap()),
            ("hubspot", Regex::new(r"(?i)js\.hs-scripts\.com|hsforms\.net").unwrap()),
            ("sanity", Regex::new(r"(?i)cdn\.sanity\.io").unwrap()),
            ("contentful", Regex::new(r"(?i)images\.ctfassets\.net").unwrap()),
            ("umbraco", Regex::new(r"(?i)/Umbraco/Api").unwrap()),
            ("sitecore", Regex::new(r"(?i)edge\.sitecorecloud\.io|SC_ANALYTICS_GLOBAL_COOKIE").unwrap()),
            ("sentry", Regex::new(r"(?i)\.sentry-cdn\.com/|ingest\.(?:us\.|de\.)?sentry\.io").unwrap()),
            ("ga4", Regex::new(r"(?i)googletagmanager\.com/gtag/js").unwrap()),
            ("legacy-ua", Regex::new(r"(?i)google-analytics\.com/analytics\.js").unwrap()),
            ("angular", Regex::new(r"(?i)_ngcontent-|ɵɵdefineComponent|@angular/core|ng-version=").unwrap()),
            ("vite", Regex::new(r"(?i)/@vite/client|__vite_plugin_react_preamble_installed__|__vite__mapDeps|vite:preloadError").unwrap()),
            ("supabase", Regex::new(r"(?i)\.supabase\.co|@supabase/supabase-js|cdn\.supabase\.com").unwrap()),
            ("firebase", Regex::new(r"(?i)firebase(?:js/[\d.]+/|\.min\.js)|__FIREBASE_DEFAULTS__|firebaseio\.com|firebaseapp\.com").unwrap()),
        ],
    })
}

fn is_header_or_title_only_tech(name: &str) -> bool {
    matches!(
        name,
        "vercel" | "netlify" | "railway" | "render" | "flyio" | "bunny" | "heroku" | "azure"
            | "fastly" | "akamai" | "aws-cloudfront" | "github-pages" | "deno-deploy" | "imperva"
            | "sucuri" | "nginx" | "openresty" | "caddy" | "varnish" | "litespeed" | "apache"
            | "iis" | "tomcat" | "jetty" | "hono" | "rails" | "django" | "laravel" | "strapi"
            | "directus" | "statamic" | "craft-cms" | "grafana" | "prometheus" | "kibana"
            | "uptime-kuma" | "zabbix" | "jenkins" | "gitlab" | "harbor" | "argocd" | "rancher"
            | "portainer" | "sonarqube" | "keycloak" | "jira" | "confluence" | "redmine"
            | "metabase" | "superset" | "airflow" | "mlflow" | "jupyterhub" | "discourse"
            | "mediawiki" | "phpmyadmin" | "adminer" | "rabbitmq" | "consul" | "nopcommerce"
            | "shift4shop" | "vtex" | "docusaurus" | "gitbook" | "mkdocs" | "vitepress" | "ghost"
            | "joomla" | "drupal" | "payload-cms" | "webflow" | "framer" | "astro"
    )
}

fn apply_implied_techs(detected: &mut Vec<String>) {
    const IMPLIES: &[(&str, &str)] = &[
        ("woocommerce", "wordpress"),
        ("wordfence", "wordpress"),
        ("nextjs", "react"),
        ("gatsby", "react"),
        ("remix", "react"),
        ("nuxtjs", "vue"),
        ("livewire", "laravel"),
        ("shopify-inbox", "shopify"),
    ];
    let mut additions: Vec<String> = Vec::new();
    for (child, parent) in IMPLIES {
        if detected.iter().any(|t| t == child)
            && !detected.iter().any(|t| t == parent)
            && !additions.iter().any(|t| t == parent)
        {
            additions.push((*parent).to_string());
        }
    }
    detected.extend(additions);
}

fn append_bytes_capped(buf: &mut Vec<u8>, chunk: &[u8], max_bytes: usize) -> bool {
    let remaining = max_bytes.saturating_sub(buf.len());
    if remaining == 0 {
        return true;
    }
    let take = chunk.len().min(remaining);
    buf.extend_from_slice(&chunk[..take]);
    buf.len() >= max_bytes
}

async fn read_body_capped(mut resp: reqwest::Response, max_bytes: usize) -> String {
    let mut buf = Vec::with_capacity(max_bytes.min(64 * 1024));
    while let Ok(Some(chunk)) = resp.chunk().await {
        if append_bytes_capped(&mut buf, &chunk, max_bytes) {
            break;
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn is_spa_html(html: &str) -> bool {
    let sp = spa_patterns();
    let sample = utf8_prefix(html, 100_000);
    if !sp.script_src.is_match(sample)
        && !sp.modulepreload_hr.is_match(sample)
        && !sp.modulepreload_rh.is_match(sample)
    {
        return false;
    }
    if sp.root_mount.is_match(sample) || sp.noscript_js.is_match(sample) {
        return true;
    }
    let low = sample.to_lowercase();
    if !low.contains("type=\"module\"") && !low.contains("type='module'") {
        return false;
    }
    let stripped = sp.strip_noise.replace_all(sample, " ");
    let text = sp.tags.replace_all(&stripped, " ");
    text.split_whitespace().map(str::len).sum::<usize>() < 400
}

fn is_skipped_js_asset(path_lower: &str) -> bool {
    if [".map", ".css", ".json", ".png", ".jpg", ".jpeg", ".svg", ".webp", ".woff", ".woff2", ".ico"]
        .iter()
        .any(|ext| path_lower.ends_with(ext))
    {
        return true;
    }
    const SKIP_TOKENS: &[&str] = &[
        "polyfill", "modernizr", "analytics.js", "gtag", "gtm.js", "fbevents", "jquery",
        "bootstrap", "popper", "recaptcha", "hcaptcha", "turnstile", "cookiebot", "onetrust",
    ];
    SKIP_TOKENS.iter().any(|tok| path_lower.contains(tok))
}

fn is_priority_app_bundle(path_lower: &str) -> bool {
    const PRIORITY_TOKENS: &[&str] = &[
        "/_next/static/chunks/app/", "/_next/static/chunks/pages/", "/static/js/main",
        "/assets/index", "/assets/app", "/assets/main", "/main", "/index",
        "/app.", "/app-", "/bundle", "/entry", "/client",
    ];
    PRIORITY_TOKENS.iter().any(|tok| path_lower.contains(tok))
}

fn extract_spa_script_urls(html: &str, base_url: &str, root_domain: &str) -> Vec<String> {
    let Ok(base) = reqwest::Url::parse(base_url) else {
        return Vec::new();
    };
    let Some(base_host) = base.host_str().map(|h| h.to_lowercase()) else {
        return Vec::new();
    };
    let base_bare = base_host.strip_prefix("www.").unwrap_or(&base_host);
    let root_low = root_domain.trim().to_lowercase();
    let sp = spa_patterns();
    let sample = utf8_prefix(html, MAX_CRAWL_BODY_BYTES);

    let mut raw_candidates = Vec::new();
    for cap in sp.script_src.captures_iter(sample) {
        raw_candidates.push(cap[1].trim().to_string());
    }
    for cap in sp.modulepreload_hr.captures_iter(sample) {
        raw_candidates.push(cap[1].trim().to_string());
    }
    for cap in sp.modulepreload_rh.captures_iter(sample) {
        raw_candidates.push(cap[1].trim().to_string());
    }

    let mut primary = Vec::new();
    let mut secondary = Vec::new();
    let mut seen = BTreeSet::new();
    for raw in raw_candidates {
        if raw.is_empty() || raw.starts_with("data:") || raw.starts_with("javascript:") {
            continue;
        }
        let Ok(resolved) = base.join(&raw) else { continue };
        if !matches!(resolved.scheme(), "http" | "https") {
            continue;
        }
        let Some(host) = resolved.host_str().map(|h| h.to_lowercase()) else { continue };
        let host_bare = host.strip_prefix("www.").unwrap_or(&host);
        let same_site = host_bare == base_bare
            || (!root_low.is_empty()
                && (host_bare == root_low || host_bare.ends_with(&format!(".{root_low}"))));
        if !same_site {
            continue;
        }
        let path_low = resolved.path().to_lowercase();
        if is_skipped_js_asset(&path_low) {
            continue;
        }
        let url_str = resolved.to_string();
        if !seen.insert(url_str.clone()) {
            continue;
        }
        if is_priority_app_bundle(&path_low) {
            primary.push(url_str);
        } else {
            secondary.push(url_str);
        }
    }
    primary.extend(secondary);
    primary.truncate(MAX_SPA_JS_FILES);
    primary
}

fn is_js_content_type(content_type: &str, url: &str) -> bool {
    let ct = content_type.trim().to_lowercase();
    if ct.contains("html") || ct.contains("image/") || ct.contains("font/") || ct.contains("css") {
        return false;
    }
    if ct.contains("javascript") || ct.contains("ecmascript") {
        return true;
    }
    if ct.is_empty() || ct.contains("text/plain") || ct.contains("octet-stream") {
        let path = reqwest::Url::parse(url)
            .ok()
            .map(|u| u.path().to_lowercase())
            .unwrap_or_else(|| url.to_lowercase());
        return path.ends_with(".js") || path.ends_with(".mjs") || path.ends_with(".cjs");
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn scan_js_bundle_content(
    js_body: &str,
    detected: &mut Vec<String>,
    chat_kinds: &mut BTreeSet<String>,
    chat_providers: &mut BTreeSet<String>,
    has_chat_widget: &mut String,
    ad_pixels: &mut Vec<String>,
    whatsapp_phone: &mut String,
    social_links: &mut Vec<String>,
    seen_soc: &mut BTreeSet<String>,
    emails_set: &mut BTreeSet<String>,
    email_source: &mut String,
) {
    let pats = patterns();
    let sp = spa_patterns();
    let sample = utf8_prefix(js_body, MAX_SPA_JS_BYTES);

    let mut push_tech = |name: &str| {
        if !detected.iter().any(|t| t == name) {
            detected.push(name.to_string());
        }
    };
    for (name, re) in &pats.techs {
        if is_header_or_title_only_tech(name) || sp.js_overrides.iter().any(|(ov, _)| ov == name) {
            continue;
        }
        if re.is_match(sample) {
            push_tech(name);
        }
    }
    for (name, re) in &sp.js_overrides {
        if re.is_match(sample) {
            push_tech(name);
        }
    }
    if sp.ga4_id.find_iter(sample).any(|m| m.as_str()[2..].bytes().any(|b| b.is_ascii_digit())) {
        push_tech("ga4");
    }
    if sp.legacy_ua_id.is_match(sample) {
        push_tech("legacy-ua");
    }
    apply_implied_techs(detected);

    for (prov, kind, re) in &pats.chat_widgets {
        let matched = if *prov == "floating-whatsapp" {
            let low = sample.to_lowercase();
            low.contains("whatsapp-chat-button") || (low.contains("elfsight") && low.contains("whatsapp"))
        } else {
            re.is_match(sample)
        };
        if matched {
            chat_kinds.insert((*kind).to_string());
            chat_providers.insert((*prov).to_string());
            if *kind != "whatsapp_link" {
                *has_chat_widget = "yes".into();
            }
        }
    }
    for (px, re) in &pats.ad_pixels {
        let hit = if *px == "google-ads" {
            sp.aw_id.is_match(sample) || sample.contains("googleadservices.com/pagead/conversion")
        } else {
            re.is_match(sample)
        };
        if hit && !ad_pixels.iter().any(|p| p == px) {
            ad_pixels.push((*px).to_string());
        }
    }
    if whatsapp_phone.is_empty() {
        if let Some(cap) = pats.whatsapp_phone.captures(sample) {
            *whatsapp_phone = format!("+{}", &cap[1]);
        }
    }
    if social_links.len() < 4 {
        for m in pats.social_links.find_iter(sample) {
            let u = m.as_str().trim_end_matches('/').to_string();
            if seen_soc.insert(u.to_lowercase()) {
                social_links.push(u);
                if social_links.len() >= 4 {
                    break;
                }
            }
        }
    }
    if emails_set.is_empty() {
        for m in pats.email.find_iter(utf8_prefix(sample, 150_000)) {
            let em = m.as_str().to_lowercase().trim_matches('.').to_string();
            if let Some((_, d)) = em.split_once('@') {
                if !IGNORED_EMAIL_DOMAINS.contains(&d)
                    && !em.ends_with(".png")
                    && !em.ends_with(".jpg")
                    && !em.ends_with(".svg")
                    && !em.ends_with(".js")
                    && !em.ends_with(".css")
                {
                    emails_set.insert(em);
                    if emails_set.len() >= 5 {
                        break;
                    }
                }
            }
        }
        if !emails_set.is_empty() {
            *email_source = "js_bundle".to_string();
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn fetch_and_scan_spa_js(
    client: &reqwest::Client,
    html: &str,
    final_url: &str,
    root_domain: &str,
    detected: &mut Vec<String>,
    chat_kinds: &mut BTreeSet<String>,
    chat_providers: &mut BTreeSet<String>,
    has_chat_widget: &mut String,
    ad_pixels: &mut Vec<String>,
    whatsapp_phone: &mut String,
    social_links: &mut Vec<String>,
    seen_soc: &mut BTreeSet<String>,
    emails_set: &mut BTreeSet<String>,
    email_source: &mut String,
) {
    if !is_spa_html(html) {
        return;
    }
    let script_urls = extract_spa_script_urls(html, final_url, root_domain);
    if script_urls.is_empty() {
        return;
    }
    let mut total_bytes = 0usize;
    for js_url in script_urls {
        let remaining = MAX_SPA_JS_TOTAL_BYTES.saturating_sub(total_bytes);
        if remaining < 1024 || !is_safe_callback_url(&js_url).await {
            continue;
        }
        let Ok(jr) = client.get(&js_url).timeout(Duration::from_secs(5)).send().await else {
            continue;
        };
        if !jr.status().is_success() {
            continue;
        }
        let jct = jr
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !is_js_content_type(jct, jr.url().as_str()) {
            continue;
        }
        let js_body = read_body_capped(jr, MAX_SPA_JS_BYTES.min(remaining)).await;
        if js_body.is_empty() {
            continue;
        }
        total_bytes += js_body.len();
        scan_js_bundle_content(
            &js_body,
            detected,
            chat_kinds,
            chat_providers,
            has_chat_widget,
            ad_pixels,
            whatsapp_phone,
            social_links,
            seen_soc,
            emails_set,
            email_source,
        );
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrawlHostTarget {
    pub hostname: String,
    pub detections: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignedCrawlTask {
    pub task_id: String,
    pub coordinator_pubkey: String,
    pub timestamp: i64,
    pub hosts: Vec<CrawlHostTarget>,
    #[serde(default)]
    pub callback_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushTaskEnvelope {
    pub task: SignedCrawlTask,
    pub coordinator_signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CrawlJobGossip {
    TaskOffer {
        task: SignedCrawlTask,
        coordinator_signature: String,
    },
    TaskClaim {
        task_id: String,
        node_pubkey: String,
        timestamp: i64,
        signature: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExpiredDomainRow {
    pub root_domain: String,
    pub tld: String,
    pub detections_2018: i64,
    pub dns_status: i64,
    pub ns_count: i64,
    pub rdap_status: i64,
    pub verdict: String,
    pub checked_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveAuditRow {
    pub hostname: String,
    pub tech_2018: String,
    pub detections_2018: i64,
    pub status_code: i64,
    pub final_url: String,
    pub is_https: i64,
    pub ttfb_ms: i64,
    pub title: String,
    pub generator: String,
    pub detected_techs: String,
    pub emails: String,
    pub contact_links: String,
    pub issues: String,
    pub state: String,
    pub error: String,
    pub scanned_at: String,
    pub has_chat_widget: Option<String>,
    pub chat_kinds: Option<String>,
    pub chat_providers: Option<String>,
    pub widget_evidence: Option<String>,
    pub email_source: Option<String>,
    pub whatsapp_phone: Option<String>,
    pub ad_pixels: Option<String>,
    pub social_links: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub business_address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub business_city: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub business_country: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maps_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geo_lat_lng: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta_description: Option<String>,
    pub expired_check: Option<ExpiredDomainRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeCrawlResult {
    pub audit: LiveAuditRow,
    pub resolved_ips: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmitTaskBody {
    pub task_id: String,
    pub node_pubkey: String,
    pub timestamp: i64,
    pub results: Vec<NodeCrawlResult>,
    pub signature: String,
}

pub struct CrawlMeshState {
    pub signing_key: Arc<SigningKey>,
    pub node_pubkey: String,
    pub active_tasks: AtomicUsize,
    pub max_concurrent_tasks: usize,
    pub host_concurrency: usize,
    pub completed_tasks: AtomicU64,
    pub claimed_tasks: DashMap<String, String>,
    pub results_cache: DashMap<String, SubmitTaskBody>,
    pub published_callbacks: DashMap<String, String>,
    pub jobs_outbound_tx: mpsc::UnboundedSender<Bytes>,
    pub results_outbound_tx: mpsc::UnboundedSender<Bytes>,
    http_client: reqwest::Client,
}

static GLOBAL_CRAWL_MESH: OnceLock<Arc<CrawlMeshState>> = OnceLock::new();

pub fn global_crawl_mesh() -> Option<Arc<CrawlMeshState>> {
    GLOBAL_CRAWL_MESH.get().cloned()
}

/// Create the shared `CrawlMeshState` and the outbound receivers that `IrohNetwork::run`
/// drains into the two Iroh Gossip topics (`cyberfly-crawl-jobs-v1`, `cyberfly-crawl-results-v1`).
pub fn init_crawl_mesh(
    signing_key: Arc<SigningKey>,
) -> (
    Arc<CrawlMeshState>,
    mpsc::UnboundedReceiver<Bytes>,
    mpsc::UnboundedReceiver<Bytes>,
) {
    let (jobs_tx, jobs_rx) = mpsc::unbounded_channel();
    let (results_tx, results_rx) = mpsc::unbounded_channel();
    let node_pubkey = hex::encode(signing_key.verifying_key().to_bytes());
    let max_concurrent_tasks = std::env::var("CYBERFLY_CRAWL_MAX_TASKS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(3)
        .clamp(1, 8);
    let host_concurrency = std::env::var("CYBERFLY_CRAWL_HOST_CONCURRENCY")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(25)
        .clamp(1, 50);

    let mesh = Arc::new(CrawlMeshState {
        signing_key,
        node_pubkey,
        active_tasks: AtomicUsize::new(0),
        max_concurrent_tasks,
        host_concurrency,
        completed_tasks: AtomicU64::new(0),
        claimed_tasks: DashMap::new(),
        results_cache: DashMap::new(),
        published_callbacks: DashMap::new(),
        jobs_outbound_tx: jobs_tx,
        results_outbound_tx: results_tx,
        http_client: build_http_client(),
    });
    let _ = GLOBAL_CRAWL_MESH.set(mesh.clone());
    (mesh, jobs_rx, results_rx)
}

struct ActiveTaskGuard {
    mesh: Arc<CrawlMeshState>,
}

impl Drop for ActiveTaskGuard {
    fn drop(&mut self) {
        self.mesh.active_tasks.fetch_sub(1, Ordering::SeqCst);
    }
}

struct CrawlPatterns {
    title: Regex,
    generator: Regex,
    email: Regex,
    parked: Regex,
    waf: Regex,
    techs: Vec<(&'static str, Regex)>,
    chat_widgets: Vec<(&'static str, &'static str, Regex)>,
    ad_pixels: Vec<(&'static str, Regex)>,
    whatsapp_phone: Regex,
    social_links: Regex,
}

fn patterns() -> &'static CrawlPatterns {
    static PATS: OnceLock<CrawlPatterns> = OnceLock::new();
    PATS.get_or_init(|| CrawlPatterns {
        title: Regex::new(r"(?is)<title[^>]*>(.*?)</title>").unwrap(),
        generator: Regex::new(r#"(?i)<meta[^>]+name=["']generator["'][^>]+content=["']([^"']+)["']"#).unwrap(),
        email: Regex::new(r"[a-zA-Z0-9._%+-]+@[a-zA-Z0-9.-]+\.[a-zA-Z]{2,10}").unwrap(),
        parked: Regex::new(r"(?i)domain\s+(?:is\s+)?for\s+sale|buy\s+this\s+domain|sedoparking|afternic|dan\.com|hugedomains|bodis\.com|parkingcrew").unwrap(),
        waf: Regex::new(r"(?i)cf-mitigated:\s*challenge|just a moment\.\.\.|attention required!|checking your browser|datadome|perimeterx|incapsula|akamai").unwrap(),
        techs: vec![
            // E-Commerce & Payments
            ("shopify", Regex::new(r"(?i)cdn\.shopify\.com|sdks\.shopifycdn\.com|shopify-checkout-api-token|x-shopid|x-shopify-stage|Shopify\.theme|myshopify\.com").unwrap()),
            ("woocommerce", Regex::new(r"(?i)woocommerce|/wp-content/plugins/woocommerce").unwrap()),
            ("magento", Regex::new(r"(?i)Mage\.Cookies|/static/version\d+/frontend|x-magento-|magento").unwrap()),
            ("prestashop", Regex::new(r"(?i)prestashop|/modules/ps_").unwrap()),
            ("opencart", Regex::new(r"(?i)catalog/view/theme|route=common/home|opencart|OCSESSID").unwrap()),
            ("bigcommerce", Regex::new(r"(?i)cdn\d+\.bigcommerce\.com|bigcommerce").unwrap()),
            ("ecwid", Regex::new(r"(?i)app\.ecwid\.com/script\.js|app\.multiscreenstore\.com/script\.js").unwrap()),
            ("shoplazza", Regex::new(r"(?i)shoplazza_source").unwrap()),
            ("shopware", Regex::new(r"(?i)shopware|sw-csrf-token|/bundles/storefront/").unwrap()),
            ("vtex", Regex::new(r"(?i)server:\s*VTEX IO|VtexFingerPrint|VtexStoreVersion|vtex_session").unwrap()),
            ("salesforce-commerce-cloud", Regex::new(r"(?i)Demandware eCommerce Server|/demandware\.static/|dw\.ac").unwrap()),
            ("shift4shop", Regex::new(r"(?i)x-powered-by:\s*3DCART|3d_upsell\.js").unwrap()),
            ("nopcommerce", Regex::new(r#"(?i)Powered by(?:: <a[^>]+nopcommerce| nopCommerce)|content=["']nopCommerce"#).unwrap()),
            ("stripe", Regex::new(r"(?i)js\.stripe\.com/v3|checkout\.stripe\.com").unwrap()),
            ("razorpay", Regex::new(r"(?i)checkout\.razorpay\.com/v1/checkout\.js").unwrap()),
            ("paypal", Regex::new(r"(?i)paypal\.com/sdk/js|paypalobjects\.com").unwrap()),
            ("paddle", Regex::new(r"(?i)cdn\.paddle\.com/paddle/").unwrap()),
            ("lemonsqueezy", Regex::new(r"(?i)assets\.lemonsqueezy\.com/lemon\.js").unwrap()),
            ("chargebee", Regex::new(r"(?i)js\.chargebee\.com/v[\d.]+").unwrap()),
            ("recurly", Regex::new(r"(?i)js\.recurly\.com|data-recurly").unwrap()),
            ("square", Regex::new(r"(?i)js\.squareup\.com").unwrap()),
            ("braintree", Regex::new(r"(?i)js\.braintreegateway\.com").unwrap()),
            ("klarna", Regex::new(r"(?i)x\.klarnacdn\.net|klarna-placement").unwrap()),
            ("afterpay", Regex::new(r"(?i)(?:portal|static)\.afterpay\.com|present-afterpay\.js").unwrap()),
            ("affirm", Regex::new(r"(?i)\.affirm\.com/js/v[\d.]+/affirm\.js").unwrap()),
            ("mollie", Regex::new(r"(?i)js\.mollie\.com/v\d|mollie-payments-for-woocommerce").unwrap()),
            ("mercadopago", Regex::new(r"(?i)sdk\.mercadopago\.com").unwrap()),
            ("adyen", Regex::new(r"(?i)checkoutshopper-[a-z]+\.adyen\.com").unwrap()),

            // Modern Frontend, Meta-Frameworks & Libraries
            ("nextjs", Regex::new(r"(?i)__NEXT_DATA__|/_next/static/|self\.__next_f\.push|x-nextjs-cache|x-powered-by:\s*Next\.js").unwrap()),
            ("nuxtjs", Regex::new(r"(?i)__NUXT__|/_nuxt/|x-powered-by:\s*Nuxt").unwrap()),
            ("astro", Regex::new(r#"(?i)astro-island|data-astro-cid-|content=["']Astro"#).unwrap()),
            ("sveltekit", Regex::new(r#"(?i)__sveltekit_|/_app/immutable/|content=["']SvelteKit"#).unwrap()),
            ("remix", Regex::new(r"(?i)__remixContext|__remixManifest").unwrap()),
            ("gatsby", Regex::new(r#"(?i)___gatsby|content=["']Gatsby"#).unwrap()),
            ("vite", Regex::new(r"(?i)/@vite/client|__vite_plugin_react_preamble_installed__").unwrap()),
            ("react", Regex::new(r"(?i)data-reactroot|__REACT_DEVTOOLS_GLOBAL_HOOK__|react-dom").unwrap()),
            ("vue", Regex::new(r"(?i)data-v-[0-9a-f]{6,}|__VUE__").unwrap()),
            ("angular", Regex::new(r#"(?i)ng-version=["']\d+|_ngcontent-"#).unwrap()),
            ("alpinejs", Regex::new(r"(?i)alpine(?:\.min)?\.js").unwrap()),
            ("htmx", Regex::new(r"(?i)htmx\.org|hx-(?:get|post)=").unwrap()),
            ("livewire", Regex::new(r"(?i)livewire(?:\.min)?\.js|\bwire:(?:model|click|submit)").unwrap()),
            ("inertiajs", Regex::new(r"(?i)x-inertia:|data-page=.*&quot;component&quot;").unwrap()),
            ("blazor", Regex::new(r"(?i)blazor\.(?:server|webassembly|host\.min)\.js").unwrap()),
            ("jquery", Regex::new(r"(?i)jquery(?:-[\d.]+)?(?:\.min)?\.js").unwrap()),
            ("gsap", Regex::new(r"(?i)gsap(?:\.min)?\.js|cdnjs\.cloudflare\.com/ajax/libs/gsap").unwrap()),
            ("threejs", Regex::new(r"(?i)three(?:\.module)?(?:\.min)?\.js").unwrap()),
            ("chartjs", Regex::new(r"(?i)chart(?:\.umd)?(?:\.min)?\.js").unwrap()),
            ("echarts", Regex::new(r"(?i)echarts(?:\.min)?\.js").unwrap()),
            ("bootstrap", Regex::new(r"(?i)bootstrap(?:\.min)?\.(?:js|css)").unwrap()),
            ("tailwindcss", Regex::new(r"(?i)--tw-(?:border-spacing|translate|ring|shadow|font-weight|leading)|tailwindcss|@tailwindcss/browser").unwrap()),

            // Backend Frameworks
            ("rails", Regex::new(r"(?i)x-runtime:\s*0\.\d+|csrf-param.*authenticity_token").unwrap()),
            ("laravel", Regex::new(r"(?i)laravel_session|XSRF-TOKEN").unwrap()),
            ("django", Regex::new(r"(?i)csrfmiddlewaretoken|__admin_media_prefix__").unwrap()),
            ("hono", Regex::new(r"(?i)x-powered-by:\s*Hono").unwrap()),

            // CMS, Headless CMS, Docs & Site Builders
            ("wordpress", Regex::new(r#"(?i)/wp-content/|/wp-includes/|content=["']WordPress|x-pingback:[^\r\n]*/xmlrpc\.php|x-redirect-by:\s*WordPress|api\.w\.org/"#).unwrap()),
            ("drupal", Regex::new(r"(?i)Drupal\.settings|/sites/default/files|X-Generator:\s*Drupal").unwrap()),
            ("joomla", Regex::new(r#"(?i)content=["']Joomla|/media/jui/|/media/system/js/"#).unwrap()),
            ("webflow", Regex::new(r#"(?i)website-files\.com|data-wf-site|content=["']Webflow|w-webflow-badge"#).unwrap()),
            ("framer", Regex::new(r#"(?i)framerusercontent\.com|data-framer-appear-id|content=["']Framer"#).unwrap()),
            ("ghost", Regex::new(r#"(?i)content=["']Ghost|ghost-sdk|data-ghost-|x-ghost-cache-status"#).unwrap()),
            ("strapi", Regex::new(r"(?i)x-powered-by:\s*Strapi|strapi_jwt").unwrap()),
            ("sanity", Regex::new(r"(?i)cdn\.sanity\.io|x-sanity-shard:").unwrap()),
            ("contentful", Regex::new(r"(?i)x-contentful-request-id:|server:\s*Contentful|images\.ctfassets\.net").unwrap()),
            ("directus", Regex::new(r"(?i)x-powered-by:\s*Directus").unwrap()),
            ("payload-cms", Regex::new(r"(?i)payloadcms\.com|payload-theme").unwrap()),
            ("prismic", Regex::new(r"(?i)\.prismic\.io/").unwrap()),
            ("storyblok", Regex::new(r"(?i)app\.storyblok\.com|a\.storyblok\.com").unwrap()),
            ("datocms", Regex::new(r"(?i)\.datocms-assets\.com").unwrap()),
            ("statamic", Regex::new(r"(?i)x-powered-by:\s*Statamic|statamic\.cp").unwrap()),
            ("craft-cms", Regex::new(r"(?i)x-powered-by:\s*Craft CMS|CRAFT_CSRF_TOKEN|CraftSessionId").unwrap()),
            ("umbraco", Regex::new(r#"(?i)x-umbraco-version:|content=["']umbraco|/Umbraco/Api"#).unwrap()),
            ("sitecore", Regex::new(r"(?i)edge\.sitecorecloud\.io|SC_ANALYTICS_GLOBAL_COOKIE").unwrap()),
            ("aem", Regex::new(r"(?i)/etc\.clientlibs/|/etc/clientlibs/|aem-Grid").unwrap()),
            ("docusaurus", Regex::new(r#"(?i)content=["']Docusaurus|docusaurus_locale"#).unwrap()),
            ("gitbook", Regex::new(r#"(?i)content=["']GitBook"#).unwrap()),
            ("mkdocs", Regex::new(r#"(?i)content=["']mkdocs-"#).unwrap()),
            ("vitepress", Regex::new(r#"(?i)content=["']VitePress"#).unwrap()),
            ("wix", Regex::new(r"(?i)static\.wixstatic\.com|X-Wix-Request-Id|parastorage\.com").unwrap()),
            ("squarespace", Regex::new(r"(?i)static1\.squarespace\.com|squarespace-cdn\.com|server:\s*Squarespace").unwrap()),
            ("hubspot", Regex::new(r"(?i)js\.hs-scripts\.com|hsforms\.net|x-hs-content-id|x-hs-hub-id").unwrap()),

            // Cloud, Edge, Hosting & Security / WAF
            ("cloudflare", Regex::new(r"(?i)server:\s*cloudflare|cf-ray:|cf-cache-status:|challenges\.cloudflare\.com").unwrap()),
            ("vercel", Regex::new(r"(?i)x-vercel-id:|x-vercel-cache:|server:\s*Vercel").unwrap()),
            ("netlify", Regex::new(r"(?i)x-nf-request-id:|server:\s*Netlify").unwrap()),
            ("railway", Regex::new(r"(?i)server:\s*railway|x-railway-(?:edge|request-id):").unwrap()),
            ("render", Regex::new(r"(?i)x-render-origin-server:\s*Render").unwrap()),
            ("flyio", Regex::new(r"(?i)fly-request-id:|server:\s*Fly/").unwrap()),
            ("bunny", Regex::new(r"(?i)server:\s*BunnyCDN").unwrap()),
            ("heroku", Regex::new(r"(?i)via:[^\r\n]*vegur").unwrap()),
            ("azure", Regex::new(r"(?i)azure-(?:regionname|sitename|slotname)|x-ms-gateway-requestid:|ARRAffinity").unwrap()),
            ("fastly", Regex::new(r"(?i)x-served-by:\s*cache-|fastly-io|fastly-debug-digest").unwrap()),
            ("akamai", Regex::new(r"(?i)x-akamai-transformed:|x-edgeconnect-midmile-rtt:|server:\s*Akamai").unwrap()),
            ("aws-cloudfront", Regex::new(r"(?i)x-amz-cf-id:|x-amz-cf-pop:|via:\s*[^\r\n]*CloudFront").unwrap()),
            ("aws-s3", Regex::new(r"(?i)server:\s*AmazonS3|s3[^ ]*\.amazonaws\.com/").unwrap()),
            ("github-pages", Regex::new(r"(?i)server:\s*GitHub\.com|x-github-request-id:").unwrap()),
            ("deno-deploy", Regex::new(r"(?i)server:\s*deno").unwrap()),
            ("imperva", Regex::new(r"(?i)x-cdn:\s*(?:Incapsula|Imperva)|x-iinfo:|/_Incapsula_Resource").unwrap()),
            ("datadome", Regex::new(r"(?i)server:\s*DataDome|x-datadome:|ct\.datadome\.co/").unwrap()),
            ("perimeterx", Regex::new(r"(?i)client\.a\.pxi\.pub/|_pxhd|_px3").unwrap()),
            ("sucuri", Regex::new(r"(?i)x-sucuri-id:|x-sucuri-cache:|server:\s*Sucuri").unwrap()),
            ("wordfence", Regex::new(r"(?i)/wp-content/plugins/wordfence/").unwrap()),
            ("nginx", Regex::new(r"(?i)server:\s*nginx").unwrap()),
            ("openresty", Regex::new(r"(?i)server:\s*openresty").unwrap()),
            ("caddy", Regex::new(r"(?i)server:\s*caddy").unwrap()),
            ("varnish", Regex::new(r"(?i)x-varnish:|via:[^\r\n]*varnish").unwrap()),
            ("litespeed", Regex::new(r"(?i)server:\s*LiteSpeed|x-litespeed-cache").unwrap()),
            ("apache", Regex::new(r"(?i)server:\s*Apache").unwrap()),
            ("iis", Regex::new(r"(?i)server:\s*Microsoft-IIS").unwrap()),
            ("tomcat", Regex::new(r"(?i)<title[^>]*>Apache Tomcat").unwrap()),
            ("jetty", Regex::new(r"(?i)server:\s*Jetty|Powered by Jetty://").unwrap()),

            // Analytics, Telemetry, Search, Forms, Consent, Marketing & Auth
            ("ga4", Regex::new(r"(?i)G-[A-Z0-9]{8,12}|googletagmanager\.com/gtag/js").unwrap()),
            ("legacy-ua", Regex::new(r"(?i)UA-\d{4,10}-\d{1,4}|google-analytics\.com/analytics\.js").unwrap()),
            ("gtm", Regex::new(r"(?i)googletagmanager\.com/gtm\.js\?id=GTM-").unwrap()),
            ("posthog", Regex::new(r"(?i)(?:us|eu|app)\.i?\.?posthog\.com|posthog\.init").unwrap()),
            ("amplitude", Regex::new(r"(?i)cdn\.(?:segment.+)?amplitude(?:\.com|-plugins)").unwrap()),
            ("datadog", Regex::new(r"(?i)datadoghq-browser-agent\.com").unwrap()),
            ("new-relic", Regex::new(r"(?i)js-agent\.newrelic\.com|NREUM").unwrap()),
            ("rollbar", Regex::new(r"(?i)rollbar\.js/[\d.]+|cdn\.rollbar\.com").unwrap()),
            ("logrocket", Regex::new(r"(?i)cdn\.(?:lr-ingest|logrocket)\.(?:com|io)").unwrap()),
            ("fullstory", Regex::new(r"(?i)\.fullstory\.com/").unwrap()),
            ("heap", Regex::new(r"(?i)cdn\.heapanalytics\.com|heap-\d+\.js").unwrap()),
            ("fathom", Regex::new(r"(?i)cdn\.usefathom\.com/").unwrap()),
            ("umami", Regex::new(r"(?i)(?:^|[./])umami\.(?:js|[^/]+/(?:script|u)\.js)").unwrap()),
            ("clarity", Regex::new(r"(?i)clarity\.ms/tag/").unwrap()),
            ("hotjar", Regex::new(r"(?i)static\.hotjar\.com/c/hotjar-").unwrap()),
            ("plausible", Regex::new(r"(?i)plausible\.io/js/(?:script|plausible)").unwrap()),
            ("mixpanel", Regex::new(r"(?i)cdn\.mxpnl\.com|mixpanel\.init").unwrap()),
            ("segment", Regex::new(r"(?i)cdn\.segment\.com/analytics\.js").unwrap()),
            ("launchdarkly", Regex::new(r"(?i)(?:\.|-)launchdarkly(?:\.com/|-sdk\.)").unwrap()),
            ("statsig", Regex::new(r"(?i)x-statsig-region:|statsigapi\.net").unwrap()),
            ("optimizely", Regex::new(r"(?i)optimizely\.com/.*\.js|optimizelyEndUserId").unwrap()),
            ("vwo", Regex::new(r"(?i)dev\.visualwebsiteoptimizer\.com/").unwrap()),
            ("abtasty", Regex::new(r"(?i)try\.abtasty\.com").unwrap()),
            ("algolia", Regex::new(r"(?i)algoliasearch|\.algolia\.net").unwrap()),
            ("meilisearch", Regex::new(r"(?i)\.meilisearch\.com").unwrap()),
            ("typesense", Regex::new(r"(?i)typesense\.min\.js|typesense-api").unwrap()),
            ("typeform", Regex::new(r"(?i)embed\.typeform\.com/").unwrap()),
            ("tally", Regex::new(r"(?i)tally\.so/widgets/embed\.js").unwrap()),
            ("jotform", Regex::new(r"(?i)\.jotform\.com/").unwrap()),
            ("calendly", Regex::new(r"(?i)assets\.calendly\.com/").unwrap()),
            ("klaviyo", Regex::new(r"(?i)(?:static\.)?klaviyo\.com").unwrap()),
            ("convertkit", Regex::new(r"(?i)\.convertkit\.com").unwrap()),
            ("activecampaign", Regex::new(r"(?i)\.activehosted\.com|\.app-us1\.com|activecampaign-subscription-forms").unwrap()),
            ("customerio", Regex::new(r"(?i)assets\.customer\.io").unwrap()),
            ("braze", Regex::new(r"(?i)js\.appboycdn\.com/web-sdk/").unwrap()),
            ("onesignal", Regex::new(r"(?i)cdn\.onesignal\.com").unwrap()),
            ("cookieyes", Regex::new(r"(?i)(?:app|cdn-cookieyes)\.cookieyes\.com/client_data/").unwrap()),
            ("onetrust", Regex::new(r"(?i)cdn\.cookielaw\.org|otSDKStub\.js|OptanonConsent").unwrap()),
            ("cookiebot", Regex::new(r"(?i)consent\.cookiebot\.com").unwrap()),
            ("osano", Regex::new(r"(?i)cmp\.osano\.com/").unwrap()),
            ("termly", Regex::new(r"(?i)app\.termly\.io/embed\.min\.js").unwrap()),
            ("sentry", Regex::new(r"(?i)\.sentry-cdn\.com/|sentry-trace:").unwrap()),
            ("auth0", Regex::new(r"(?i)x-auth0-requestid:|/auth0(?:-js)?/.*auth0(?:\.min)?\.js").unwrap()),
            ("firebase", Regex::new(r"(?i)firebase(?:js/[\d.]+/|\.min\.js)|__FIREBASE_DEFAULTS__").unwrap()),
            ("clerk", Regex::new(r"(?i)clerk\.[a-z0-9.-]+/npm/@clerk|__clerk_db_jwt").unwrap()),
            ("supabase", Regex::new(r"(?i)supabase\.co/(?:auth|rest)/v1|@supabase/supabase-js|cdn\.supabase\.com").unwrap()),
            ("turnstile", Regex::new(r"(?i)challenges\.cloudflare\.com/turnstile/v0/api\.js").unwrap()),
            ("hcaptcha", Regex::new(r"(?i)hcaptcha\.com/\d+/api\.js").unwrap()),
            ("recaptcha", Regex::new(r"(?i)google\.com/recaptcha/api\.js|gstatic\.com/recaptcha/").unwrap()),

            // DevOps, CI/CD, Observability & Enterprise Self-Hosted (FingerprintHub)
            ("grafana", Regex::new(r"(?i)grafana_icon\.svg|grafana-app|window\.grafanabootdata\s*=").unwrap()),
            ("prometheus", Regex::new(r"(?i)<title[^>]*>Prometheus\b").unwrap()),
            ("kibana", Regex::new(r"(?i)<title[^>]*>Kibana").unwrap()),
            ("uptime-kuma", Regex::new(r"(?i)<title[^>]*>Uptime[- ]Kuma").unwrap()),
            ("zabbix", Regex::new(r"(?i)zabbix sia|images/general/zabbix\.ico").unwrap()),
            ("jenkins", Regex::new(r"(?i)x-jenkins:|x-jenkins-session:|jenkins-agent-").unwrap()),
            ("gitlab", Regex::new(r"(?i)navbar-gitlab|about\.gitlab\.com/").unwrap()),
            ("harbor", Regex::new(r"(?i)<title>\s*Harbor\s*</title>").unwrap()),
            ("argocd", Regex::new(r"(?i)<title>\s*Argo CD\s*</title>").unwrap()),
            ("rancher", Regex::new(r"(?i)<title[^>]*>Rancher").unwrap()),
            ("portainer", Regex::new(r#"(?i)ng-app=["']portainer["']"#).unwrap()),
            ("sonarqube", Regex::new(r#"(?i)content=["']SonarQube"#).unwrap()),
            ("keycloak", Regex::new(r"(?i)<title[^>]*>(?:Log|Sign) in to Keycloak").unwrap()),
            ("jira", Regex::new(r"(?i)ams-build-number|com\.atlassian\.jira|jira\.webresources").unwrap()),
            ("confluence", Regex::new(r"(?i)x-confluence-request-time:|com-atlassian-confluence").unwrap()),
            ("redmine", Regex::new(r#"(?i)<title[^>]*>Redmine|content=["']Redmine"#).unwrap()),
            ("metabase", Regex::new(r"(?i)_metabaseBootstrap|_metabaseLocalization").unwrap()),
            ("superset", Regex::new(r"(?i)<title>\s*Superset\s*</title>|superset-logo-").unwrap()),
            ("airflow", Regex::new(r"(?i)<span>\s*Airflow\s*</span>|/static/pin_100\.png").unwrap()),
            ("mlflow", Regex::new(r"(?i)<title[^>]*>MLflow").unwrap()),
            ("jupyterhub", Regex::new(r"(?i)<title[^>]*>JupyterHub").unwrap()),
            ("discourse", Regex::new(r#"(?i)content=["']Discourse|data-discourse-setup"#).unwrap()),
            ("mediawiki", Regex::new(r#"(?i)Powered by MediaWiki|content=["']MediaWiki"#).unwrap()),
            ("phpmyadmin", Regex::new(r"(?i)pma_password|phpmyadmin\.css\.php|set-cookie:\s*phpmyadmin=").unwrap()),
            ("adminer", Regex::new(r"(?i)www\.adminer\.org/").unwrap()),
            ("rabbitmq", Regex::new(r"(?i)<title[^>]*>RabbitMQ Management").unwrap()),
            ("consul", Regex::new(r"(?i)<title[^>]*>Consul by HashiCorp").unwrap()),
        ],
        chat_widgets: vec![
            ("tawk.to", "live_chat", Regex::new(r"(?i)embed\.tawk\.to").unwrap()),
            ("zendesk", "live_chat", Regex::new(r"(?i)static\.zdassets\.com|v2\.zopim\.com").unwrap()),
            ("freshchat", "live_chat", Regex::new(r"(?i)wchat\.freshchat\.com|fw-cdn\.com").unwrap()),
            ("intercom", "live_chat", Regex::new(r"(?i)widget\.intercom\.io|js\.intercomcdn\.com").unwrap()),
            ("crisp", "live_chat", Regex::new(r"(?i)client\.crisp\.chat").unwrap()),
            ("tidio", "live_chat", Regex::new(r"(?i)code\.tidio\.co").unwrap()),
            ("drift", "live_chat", Regex::new(r"(?i)js\.driftt\.com").unwrap()),
            ("ada", "live_chat", Regex::new(r"(?i)static\.ada\.support").unwrap()),
            ("gorgias", "live_chat", Regex::new(r"(?i)config\.gorgias\.chat|gorgias-chat-bundle").unwrap()),
            ("livechat", "live_chat", Regex::new(r"(?i)cdn\.livechatinc\.com/tracking\.js").unwrap()),
            ("helpscout", "live_chat", Regex::new(r"(?i)beacon-v2\.helpscout\.net").unwrap()),
            ("front-chat", "live_chat", Regex::new(r"(?i)chat-assets\.frontapp\.com").unwrap()),
            ("kustomer", "live_chat", Regex::new(r"(?i)cdn\.kustomerapp\.com").unwrap()),
            ("gladly", "live_chat", Regex::new(r"(?i)cdn\.gladly\.com").unwrap()),
            ("olark", "live_chat", Regex::new(r"(?i)\.olark\.com/").unwrap()),
            ("smartsupp", "live_chat", Regex::new(r"(?i)\.smartsuppchat\.com").unwrap()),
            ("liveperson", "live_chat", Regex::new(r"(?i)lptag\.liveperson\.net").unwrap()),
            ("shopify-inbox", "live_chat", Regex::new(r"(?i)shopify-chat-app|shopifycloud\.com/shopify-chat").unwrap()),
            ("hubspot-chat", "live_chat", Regex::new(r"(?i)js\.hs-scripts\.com|hubspot-messages-iframe").unwrap()),
            ("floating-whatsapp", "whatsapp_widget", Regex::new(r"(?i)whatsapp-chat-button|joinchat|wa-widget|elfsight.*whatsapp").unwrap()),
            ("wa.me", "whatsapp_link", Regex::new(r#"(?i)https?://(?:wa\.me|api\.whatsapp\.com/send)/[^\s'"<>]{3,60}"#).unwrap()),
        ],
        ad_pixels: vec![
            ("meta-pixel", Regex::new(r"(?i)connect\.facebook\.net/[^'\s]+fbevents\.js|fbq\(\s*['\x22]init['\x22]").unwrap()),
            ("google-ads", Regex::new(r"(?i)AW-\d{8,12}|googleadservices\.com/pagead/conversion").unwrap()),
            ("tiktok-pixel", Regex::new(r"(?i)analytics\.tiktok\.com/i18n/pixel").unwrap()),
            ("pinterest-tag", Regex::new(r"(?i)s\.pinimg\.com/ct/core\.js").unwrap()),
            ("linkedin-insight", Regex::new(r"(?i)snap\.licdn\.com/li\.lms-analytics/insight\.min\.js").unwrap()),
        ],
        whatsapp_phone: Regex::new(r"(?i)(?:wa\.me/|whatsapp\.com/send/?\?[^'\x22\s]*phone=)\+?(\d{8,15})").unwrap(),
        social_links: Regex::new(r#"(?i)https?://(?:www\.)?(?:instagram\.com|linkedin\.com/company|facebook\.com|x\.com|twitter\.com)/[a-zA-Z0-9._-]{2,40}"#).unwrap(),
    })
}

pub fn whitelisted_coordinator_pubkeys() -> HashSet<String> {
    let raw = std::env::var("CYBERFLY_CRAWL_COORDINATOR_PUBKEYS")
        .unwrap_or_else(|_| DEFAULT_QEFRO_COORDINATOR_PUBKEY.to_string());
    raw.split(',')
        .map(|s| s.trim().to_lowercase())
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .collect()
}

pub fn verify_coordinator_task(task: &SignedCrawlTask, signature_hex: &str) -> Result<(), String> {
    let whitelist = whitelisted_coordinator_pubkeys();
    let pk = task.coordinator_pubkey.trim().to_lowercase();
    if !whitelist.contains(&pk) {
        return Err("Coordinator Ed25519 pubkey is not whitelisted".into());
    }
    if task.hosts.is_empty() || task.hosts.len() > 50 {
        return Err("Task hosts count must be between 1 and 50".into());
    }
    validate_timestamp(task.timestamp, Some(300)).map_err(|e| e.to_string())?;
    let pk_bytes = hex::decode(&pk).map_err(|_| "Invalid pubkey hex".to_string())?;
    let sig_bytes = hex::decode(signature_hex.trim()).map_err(|_| "Invalid signature hex".to_string())?;
    let hosts_csv = task
        .hosts
        .iter()
        .map(|h| h.hostname.as_str())
        .collect::<Vec<_>>()
        .join(",");
    let canonical = format!("task|{}|{}|{}|{}", task.task_id, pk, task.timestamp, hosts_csv);
    verify_signature(&pk_bytes, canonical.as_bytes(), &sig_bytes).map_err(|e| e.to_string())
}

fn verify_gossip_claim(task_id: &str, node_pubkey: &str, timestamp: i64, sig_hex: &str) -> bool {
    if validate_timestamp(timestamp, Some(300)).is_err() {
        return false;
    }
    let pk = node_pubkey.trim().to_lowercase();
    let Ok(pk_bytes) = hex::decode(&pk) else { return false };
    let Ok(sig_bytes) = hex::decode(sig_hex.trim()) else { return false };
    let msg = format!("gossip_claim|{task_id}|{pk}|{timestamp}");
    verify_signature(&pk_bytes, msg.as_bytes(), &sig_bytes).is_ok()
}

pub fn verify_node_submission(sub: &SubmitTaskBody) -> bool {
    if validate_timestamp(sub.timestamp, Some(300)).is_err() {
        return false;
    }
    let pk = sub.node_pubkey.trim().to_lowercase();
    let Ok(pk_bytes) = hex::decode(&pk) else { return false };
    let Ok(sig_bytes) = hex::decode(sub.signature.trim()) else { return false };
    let summary = sub
        .results
        .iter()
        .map(|r| format!("{}:{}:{}", r.audit.hostname, r.audit.state, r.audit.status_code))
        .collect::<Vec<_>>()
        .join("|");
    let digest = sha256_hex(&summary);
    let msg = format!("submit|{}|{pk}|{}|{digest}", sub.task_id, sub.timestamp);
    verify_signature(&pk_bytes, msg.as_bytes(), &sig_bytes).is_ok()
}

fn utf8_prefix(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn sha256_hex(input: &str) -> String {
    let mut h = Sha256::new();
    h.update(input.as_bytes());
    hex::encode(h.finalize())
}

fn jitter_delay_ms(task_id: &str, node_pubkey: &str) -> u64 {
    let mut h = Sha256::new();
    h.update(task_id.as_bytes());
    h.update(b":");
    h.update(node_pubkey.as_bytes());
    let d = h.finalize();
    let n = u64::from_le_bytes(d[..8].try_into().unwrap_or([0u8; 8]));
    60 + (n % 640)
}

fn build_http_client() -> reqwest::Client {
    let mut headers = HeaderMap::new();
    headers.insert(
        USER_AGENT,
        HeaderValue::from_static("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36"),
    );
    headers.insert(ACCEPT, HeaderValue::from_static("text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"));
    headers.insert(ACCEPT_LANGUAGE, HeaderValue::from_static("en-US,en;q=0.9"));
    headers.insert(UPGRADE_INSECURE_REQUESTS, HeaderValue::from_static("1"));
    reqwest::Client::builder()
        .default_headers(headers)
        .danger_accept_invalid_certs(true)
        .timeout(Duration::from_secs(8))
        .connect_timeout(Duration::from_secs(3))
        .redirect(reqwest::redirect::Policy::limited(5))
        .build()
        .expect("reqwest client")
}

fn is_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_unspecified()
                || a == 0
                || (a == 100 && (64..=127).contains(&b))
        }
        IpAddr::V6(v6) => {
            if let Some(m) = v6.to_ipv4_mapped() {
                return is_private_ip(IpAddr::V4(m));
            }
            let segs = v6.segments();
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (segs[0] & 0xfe00) == 0xfc00
                || (segs[0] & 0xffc0) == 0xfe80
        }
    }
}

async fn is_safe_callback_url(raw_url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(raw_url) else { return false };
    if !matches!(parsed.scheme(), "https" | "http") {
        return false;
    }
    let Some(host) = parsed.host_str() else { return false };
    let host_low = host.to_lowercase();
    if host_low == "localhost"
        || host_low.ends_with(".local")
        || host_low.ends_with(".internal")
        || host_low.parse::<IpAddr>().is_ok()
    {
        return false;
    }
    let port = parsed.port_or_known_default().unwrap_or(443);
    let ok = match tokio::time::timeout(Duration::from_secs(4), tokio::net::lookup_host((host_low.as_str(), port))).await {
        Ok(Ok(addrs)) => {
            let mut saw_any = false;
            for a in addrs {
                saw_any = true;
                if is_private_ip(a.ip()) {
                    return false;
                }
            }
            saw_any
        }
        _ => false,
    };
    ok
}

fn parse_root_and_tld(hostname: &str) -> Option<(String, String)> {
    let h = hostname.trim().to_lowercase().trim_start_matches("www.").to_string();
    let parts: Vec<&str> = h.split('.').collect();
    if parts.len() < 2 {
        return None;
    }
    let last2 = format!("{}.{}", parts[parts.len() - 2], parts[parts.len() - 1]);
    if MULTI_PART_TLDS.contains(&last2.as_str()) && parts.len() >= 3 {
        Some((format!("{}.{last2}", parts[parts.len() - 3]), last2))
    } else {
        Some((last2, parts[parts.len() - 1].to_string()))
    }
}

fn authoritative_rdap_url(tld: &str, domain: &str) -> Option<String> {
    match tld {
        "com" => Some(format!("https://rdap.verisign.com/com/v1/domain/{domain}")),
        "net" => Some(format!("https://rdap.verisign.com/net/v1/domain/{domain}")),
        "org" => Some(format!("https://rdap.publicinterestregistry.org/rdap/domain/{domain}")),
        "io" | "ai" | "info" => Some(format!("https://rdap.identitydigital.services/rdap/domain/{domain}")),
        "dev" | "app" => Some(format!("https://pubapi.registry.google/rdap/domain/{domain}")),
        "in" => Some(format!("https://rdap.nixiregistry.in/rdap/domain/{domain}")),
        "com.br" | "br" => Some(format!("https://rdap.registro.br/domain/{domain}")),
        _ => None,
    }
}

async fn doh_ns(client: &reqwest::Client, url: &str, domain: &str) -> Option<(i64, i64)> {
    let r = client
        .get(url)
        .query(&[("name", domain), ("type", "NS")])
        .header(ACCEPT, "application/dns-json")
        .timeout(Duration::from_secs(7))
        .send()
        .await
        .ok()?;
    if !r.status().is_success() {
        return None;
    }
    let v = r.json::<serde_json::Value>().await.ok()?;
    let st = v.get("Status").and_then(|x| x.as_i64())?;
    let ans = v.get("Answer").and_then(|x| x.as_array()).map(|a| a.len() as i64).unwrap_or(0);
    Some((st, ans))
}

async fn check_expired_safe(client: &reqwest::Client, host: &str, det: i64) -> Option<ExpiredDomainRow> {
    let (root, tld) = parse_root_and_tld(host)?;
    let rdap = authoritative_rdap_url(&tld, &root)?;
    let (cf_st, cf_ns) = doh_ns(client, "https://cloudflare-dns.com/dns-query", &root).await?;
    let mut rdap_status = -1;
    let verdict = if cf_st == 3 && cf_ns == 0 {
        match doh_ns(client, "https://dns.google/resolve", &root).await {
            Some((3, 0)) => match client.get(&rdap).timeout(Duration::from_secs(8)).send().await {
                Ok(rr) => {
                    rdap_status = rr.status().as_u16() as i64;
                    let body = rr.text().await.unwrap_or_default().to_lowercase();
                    let bad = body.contains("server not found")
                        || body.contains("not supported")
                        || body.contains("rate limit");
                    if rdap_status == 404 && !bad {
                        "AVAILABLE".to_string()
                    } else if rdap_status == 200 {
                        "registered_no_ns".to_string()
                    } else {
                        format!("nxdomain_rdap_{rdap_status}")
                    }
                }
                Err(_) => "nxdomain_rdap_err".to_string(),
            },
            Some((0, n)) if n > 0 => "registered_active".to_string(),
            _ => "dns_disagreement".to_string(),
        }
    } else if cf_st == 0 && cf_ns > 0 {
        "registered_active".to_string()
    } else {
        format!("dns_status_{cf_st}")
    };

    Some(ExpiredDomainRow {
        root_domain: root,
        tld,
        detections_2018: det,
        dns_status: cf_st,
        ns_count: cf_ns,
        rdap_status,
        verdict,
        checked_at: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    })
}

async fn crawl_single(client: &reqwest::Client, target: CrawlHostTarget) -> NodeCrawlResult {
    let host = target.hostname.trim().to_lowercase();
    let now = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);

    // SSRF Guard: resolve DNS first & refuse IP literals or private/metadata targets
    let mut resolved_ips = Vec::new();
    let blocked = host.is_empty()
        || host == "localhost"
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host.parse::<IpAddr>().is_ok();
    if !blocked {
        if let Ok(Ok(addrs)) =
            tokio::time::timeout(Duration::from_millis(2500), tokio::net::lookup_host((host.as_str(), 443))).await
        {
            let mut seen = BTreeSet::new();
            for a in addrs {
                if is_private_ip(a.ip()) {
                    return NodeCrawlResult {
                        audit: LiveAuditRow {
                            hostname: host.clone(), tech_2018: "cyberfly".into(), detections_2018: target.detections,
                            status_code: 0, final_url: String::new(), is_https: 0, ttfb_ms: 0,
                            title: String::new(), generator: String::new(), detected_techs: String::new(),
                            emails: String::new(), contact_links: String::new(), issues: "PRIVATE_TARGET_BLOCKED".into(),
                            state: "blocked_ssrf".into(), error: "Private IP refused".into(), scanned_at: now,
                            has_chat_widget: Some("no".into()), chat_kinds: Some(String::new()),
                            chat_providers: Some(String::new()), widget_evidence: Some(String::new()),
                            email_source: Some(String::new()), whatsapp_phone: Some(String::new()),
                            ad_pixels: Some(String::new()), social_links: Some(String::new()),
                            business_address: Some(String::new()), business_city: Some(String::new()),
                            business_country: Some(String::new()), maps_url: Some(String::new()),
                            geo_lat_lng: Some(String::new()), meta_description: Some(String::new()),
                            expired_check: None,
                        },
                        resolved_ips: None,
                    };
                }
                let s = a.ip().to_string();
                if seen.insert(s.clone()) && resolved_ips.len() < 6 {
                    resolved_ips.push(s);
                }
            }
        }
    } else {
        return NodeCrawlResult {
            audit: LiveAuditRow {
                hostname: host, tech_2018: "cyberfly".into(), detections_2018: target.detections,
                status_code: 0, final_url: String::new(), is_https: 0, ttfb_ms: 0,
                title: String::new(), generator: String::new(), detected_techs: String::new(),
                emails: String::new(), contact_links: String::new(), issues: "PRIVATE_TARGET_BLOCKED".into(),
                state: "blocked_ssrf".into(), error: "Invalid/private target".into(), scanned_at: now,
                has_chat_widget: Some("no".into()), chat_kinds: Some(String::new()),
                chat_providers: Some(String::new()), widget_evidence: Some(String::new()),
                email_source: Some(String::new()), whatsapp_phone: Some(String::new()),
                ad_pixels: Some(String::new()), social_links: Some(String::new()),
                            business_address: Some(String::new()), business_city: Some(String::new()),
                            business_country: Some(String::new()), maps_url: Some(String::new()),
                            geo_lat_lng: Some(String::new()), meta_description: Some(String::new()),
                            expired_check: None,
            },
            resolved_ips: None,
        };
    }

    let pats = patterns();
    let t0 = Instant::now();
    let mut status_code = 0i64;
    let mut final_url = String::new();
    let mut is_https = 0i64;
    let mut ttfb_ms = 0i64;
    let mut title = String::new();
    let mut generator = String::new();
    let mut detected: Vec<String> = Vec::new();
    let mut emails_set: BTreeSet<String> = BTreeSet::new();
    let mut issues: Vec<String> = Vec::new();
    let mut state = "dead".to_string();
    let mut error = String::new();
    let mut has_chat_widget = "no".to_string();
    let mut chat_kinds: BTreeSet<String> = BTreeSet::new();
    let mut chat_providers: BTreeSet<String> = BTreeSet::new();
    let mut whatsapp_phone = String::new();
    let mut ad_pixels: Vec<String> = Vec::new();
    let mut social_links: Vec<String> = Vec::new();
    let mut location = BusinessLocation::default();
    let mut meta_description = String::new();
    let mut email_source = String::new();

    let mut resp_opt = None;
    for scheme in ["https", "http"] {
        match client.get(format!("{scheme}://{host}")).send().await {
            Ok(r) => {
                ttfb_ms = t0.elapsed().as_millis() as i64;
                resp_opt = Some(r);
                break;
            }
            Err(e) => {
                error = if e.is_timeout() { "Timeout".into() } else { "ConnectError".into() };
                if scheme == "https" {
                    issues.push("HTTPS_FAILED".into());
                }
            }
        }
    }

    if let Some(resp) = resp_opt {
        status_code = resp.status().as_u16() as i64;
        final_url = resp.url().to_string();
        is_https = if final_url.starts_with("https://") { 1 } else { 0 };
        let headers_str = resp
            .headers()
            .iter()
            .map(|(k, v)| format!("{}: {}", k.as_str(), v.to_str().unwrap_or("")))
            .collect::<Vec<_>>()
            .join("\n");
        let body = read_body_capped(resp, MAX_CRAWL_BODY_BYTES).await;
        let head = utf8_prefix(&body, 140_000);

        if let Some(cap) = pats.title.captures(head) {
            title = cap[1].split_whitespace().collect::<Vec<_>>().join(" ").chars().take(120).collect();
        }
        if let Some(cap) = pats.generator.captures(head) {
            generator = cap[1].trim().chars().take(80).collect();
        }
        let blob = format!("{headers_str}\n{}", utf8_prefix(head, 110_000));
        for (name, re) in &pats.techs {
            if re.is_match(&blob) {
                detected.push((*name).to_string());
            }
        }
        apply_implied_techs(&mut detected);
        for (prov, kind, re) in &pats.chat_widgets {
            if re.is_match(&blob) {
                chat_kinds.insert((*kind).to_string());
                chat_providers.insert((*prov).to_string());
                if *kind != "whatsapp_link" {
                    has_chat_widget = "yes".into();
                }
            }
        }
        if let Some(cap) = pats.whatsapp_phone.captures(head) {
            whatsapp_phone = format!("+{}", &cap[1]);
        }
        for (px, re) in &pats.ad_pixels {
            if re.is_match(&blob) {
                ad_pixels.push((*px).to_string());
            }
        }
        let mut seen_soc = BTreeSet::new();
        for m in pats.social_links.find_iter(head) {
            let u = m.as_str().trim_end_matches('/').to_string();
            if seen_soc.insert(u.to_lowercase()) {
                social_links.push(u);
                if social_links.len() >= 4 {
                    break;
                }
            }
        }
        for m in pats.email.find_iter(head) {
            let em = m.as_str().to_lowercase().trim_matches('.').to_string();
            if let Some((_, d)) = em.split_once('@') {
                if !IGNORED_EMAIL_DOMAINS.contains(&d)
                    && !em.ends_with(".png")
                    && !em.ends_with(".jpg")
                    && !em.ends_with(".svg")
                {
                    emails_set.insert(em);
                    if emails_set.len() >= 5 {
                        break;
                    }
                }
            }
        }
        if !emails_set.is_empty() {
            email_source = "homepage".to_string();
        }

        let waf_blob = format!("{headers_str}\n{title}\n{}", utf8_prefix(head, 10_000));
        location = extract_business_location(head);
        meta_description = extract_meta_description(head);
        let is_waf = matches!(status_code, 401 | 403 | 429 | 503) && pats.waf.is_match(&waf_blob);
        let is_parked = pats.parked.is_match(&waf_blob);
        if status_code >= 200 && status_code < 400 && !is_waf && !is_parked {
            let root_dom = parse_root_and_tld(&host)
                .map(|(r, _)| r)
                .unwrap_or_else(|| host.clone());
            fetch_and_scan_spa_js(
                client,
                &body,
                &final_url,
                &root_dom,
                &mut detected,
                &mut chat_kinds,
                &mut chat_providers,
                &mut has_chat_widget,
                &mut ad_pixels,
                &mut whatsapp_phone,
                &mut social_links,
                &mut seen_soc,
                &mut emails_set,
                &mut email_source,
            )
            .await;
        }
        if is_waf {
            state = "live_waf_protected".into();
        } else if status_code >= 500 {
            state = "broken_5xx".into();
            issues.push("BROKEN_5XX".into());
        } else if status_code >= 400 {
            state = "http_error".into();
        } else if is_parked {
            state = "parked".into();
            issues.push("PARKED".into());
        } else {
            state = "alive".into();
        }
        if is_https == 0 {
            issues.push("NO_HTTPS".into());
        }
        if ttfb_ms > 2500 {
            issues.push("SLOW_TTFB".into());
        }
        error.clear();
    }

    let mut expired_check = None;
    if state == "dead" {
        if let Some(ec) = check_expired_safe(client, &host, target.detections).await {
            if ec.verdict == "AVAILABLE" {
                state = "expired_available".into();
                issues.push("EXPIRED_AVAILABLE".into());
            }
            expired_check = Some(ec);
        }
    }

    let emails_str = emails_set.into_iter().collect::<Vec<_>>().join(",");

    NodeCrawlResult {
        audit: LiveAuditRow {
            hostname: host,
            tech_2018: "cyberfly".into(),
            detections_2018: target.detections,
            status_code,
            final_url,
            is_https,
            ttfb_ms,
            title,
            generator,
            detected_techs: detected.join(","),
            emails: emails_str,
            contact_links: String::new(),
            issues: issues.join(","),
            state,
            error,
            scanned_at: Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            has_chat_widget: Some(has_chat_widget),
            chat_kinds: Some(chat_kinds.into_iter().collect::<Vec<_>>().join(";")),
            chat_providers: Some(chat_providers.into_iter().collect::<Vec<_>>().join(";")),
            widget_evidence: Some(String::new()),
            email_source: Some(email_source),
            whatsapp_phone: Some(whatsapp_phone),
            ad_pixels: Some(ad_pixels.join(",")),
            social_links: Some(social_links.join(";")),
            business_address: Some(location.address),
            business_city: Some(location.city),
            business_country: Some(location.country),
            maps_url: Some(location.maps_url),
            geo_lat_lng: Some(location.geo_lat_lng),
            meta_description: Some(meta_description),
            expired_check,
        },
        resolved_ips: if resolved_ips.is_empty() { None } else { Some(resolved_ips) },
    }
}

pub async fn execute_signed_task(
    client: &reqwest::Client,
    signing_key: &SigningKey,
    task: SignedCrawlTask,
    concurrency: usize,
) -> SubmitTaskBody {
    let results: Vec<NodeCrawlResult> = stream::iter(task.hosts.into_iter().take(50))
        .map(|t| crawl_single(client, t))
        .buffer_unordered(concurrency.max(1))
        .collect()
        .await;

    let node_pk = hex::encode(signing_key.verifying_key().to_bytes());
    let ts = Utc::now().timestamp_millis();
    let summary = results
        .iter()
        .map(|r| format!("{}:{}:{}", r.audit.hostname, r.audit.state, r.audit.status_code))
        .collect::<Vec<_>>()
        .join("|");
    let digest = sha256_hex(&summary);
    let msg = format!("submit|{}|{}|{}|{}", task.task_id, node_pk, ts, digest);
    let sig = signing_key.sign(msg.as_bytes());

    SubmitTaskBody {
        task_id: task.task_id,
        node_pubkey: node_pk,
        timestamp: ts,
        results,
        signature: hex::encode(sig.to_bytes()),
    }
}

impl CrawlMeshState {
    fn prune_maps_if_needed(&self) {
        if self.claimed_tasks.len() > 2000 {
            self.claimed_tasks.clear();
        }
        if self.results_cache.len() > 250 {
            self.results_cache.clear();
        }
        if self.published_callbacks.len() > 500 {
            self.published_callbacks.clear();
        }
    }

    /// Process an inbound gossip message on `cyberfly-crawl-jobs-v1`.
    pub fn handle_job_gossip(self: &Arc<Self>, payload: &[u8]) {
        let Ok(msg) = serde_json::from_slice::<CrawlJobGossip>(payload) else {
            return;
        };
        self.prune_maps_if_needed();

        match msg {
            CrawlJobGossip::TaskClaim {
                task_id,
                node_pubkey,
                timestamp,
                signature,
            } => {
                if !verify_gossip_claim(&task_id, &node_pubkey, timestamp, &signature) {
                    return;
                }
                let pk = node_pubkey.trim().to_lowercase();
                self.claimed_tasks
                    .entry(task_id)
                    .and_modify(|existing| {
                        // Deterministic tie-breaker: lowest pubkey wins if 2 nodes claimed concurrently
                        if pk < *existing {
                            *existing = pk.clone();
                        }
                    })
                    .or_insert(pk);
            }
            CrawlJobGossip::TaskOffer {
                task,
                coordinator_signature,
            } => {
                if let Err(err) = verify_coordinator_task(&task, &coordinator_signature) {
                    tracing::warn!(task_id = %task.task_id, error = %err, "Dropped unauthorized crawl TaskOffer");
                    return;
                }
                // Busy nodes skip immediately so a free node claims the task
                if self.active_tasks.load(Ordering::SeqCst) >= self.max_concurrent_tasks {
                    return;
                }
                if self.claimed_tasks.contains_key(&task.task_id) {
                    return;
                }

                let mesh = Arc::clone(self);
                tokio::spawn(async move {
                    let delay = jitter_delay_ms(&task.task_id, &mesh.node_pubkey);
                    tokio::time::sleep(Duration::from_millis(delay)).await;

                    if mesh.claimed_tasks.contains_key(&task.task_id)
                        || mesh.active_tasks.load(Ordering::SeqCst) >= mesh.max_concurrent_tasks
                    {
                        return;
                    }

                    // Broadcast our signed TaskClaim over iroh-gossip
                    mesh.claimed_tasks
                        .insert(task.task_id.clone(), mesh.node_pubkey.clone());
                    let ts = Utc::now().timestamp_millis();
                    let claim_msg = format!("gossip_claim|{}|{}|{ts}", task.task_id, mesh.node_pubkey);
                    let claim_sig = hex::encode(mesh.signing_key.sign(claim_msg.as_bytes()).to_bytes());
                    if let Ok(bytes) = serde_json::to_vec(&CrawlJobGossip::TaskClaim {
                        task_id: task.task_id.clone(),
                        node_pubkey: mesh.node_pubkey.clone(),
                        timestamp: ts,
                        signature: claim_sig,
                    }) {
                        let _ = mesh.jobs_outbound_tx.send(Bytes::from(bytes));
                    }

                    // Short tie-break window for any simultaneous claim from another node
                    tokio::time::sleep(Duration::from_millis(160)).await;
                    let won = mesh
                        .claimed_tasks
                        .get(&task.task_id)
                        .map(|winner| *winner == mesh.node_pubkey)
                        .unwrap_or(false);
                    if !won {
                        return;
                    }

                    // Atomically reserve a worker slot
                    if mesh
                        .active_tasks
                        .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |cur| {
                            if cur < mesh.max_concurrent_tasks {
                                Some(cur + 1)
                            } else {
                                None
                            }
                        })
                        .is_err()
                    {
                        return;
                    }
                    let _guard = ActiveTaskGuard {
                        mesh: Arc::clone(&mesh),
                    };

                    let callback_url = task.callback_url.clone();
                    let host_count = task.hosts.len();
                    let task_id = task.task_id.clone();
                    tracing::info!(
                        task_id = %task_id,
                        hosts = host_count,
                        "🕷️ Free CyberFly node claimed iroh-gossip crawl task"
                    );

                    let submission = execute_signed_task(&mesh.http_client, &mesh.signing_key, task, mesh.host_concurrency).await;
                    mesh.completed_tasks.fetch_add(1, Ordering::Relaxed);
                    mesh.results_cache.insert(task_id.clone(), submission.clone());

                    // 1. Broadcast signed crawl results onto `cyberfly-crawl-results-v1` via Iroh Gossip
                    if let Ok(bytes) = serde_json::to_vec(&submission) {
                        let _ = mesh.results_outbound_tx.send(Bytes::from(bytes));
                    }

                    // 2. Also POST directly to callback_url if present & passes SSRF guard
                    if let Some(cb) = callback_url {
                        if is_safe_callback_url(&cb).await {
                            let _ = mesh
                                .http_client
                                .post(&cb)
                                .json(&submission)
                                .timeout(Duration::from_secs(20))
                                .send()
                                .await;
                        }
                    }
                    tracing::info!(
                        task_id = %task_id,
                        results = submission.results.len(),
                        "✅ Published signed crawl results over iroh-gossip"
                    );
                });
            }
        }
    }

    /// Process an inbound signed `SubmitTaskBody` received on `cyberfly-crawl-results-v1`.
    pub fn handle_result_gossip(self: &Arc<Self>, payload: &[u8]) {
        let Ok(sub) = serde_json::from_slice::<SubmitTaskBody>(payload) else {
            return;
        };
        if !verify_node_submission(&sub) {
            tracing::warn!(task_id = %sub.task_id, "Dropped crawl result with invalid node Ed25519 signature");
            return;
        }
        self.prune_maps_if_needed();
        let task_id = sub.task_id.clone();
        self.results_cache.insert(task_id.clone(), sub.clone());

        // If this node was the gateway that published `task_id`, relay the gossiped result to callback_url!
        if let Some((_, cb)) = self.published_callbacks.remove(&task_id) {
            let client = self.http_client.clone();
            tokio::spawn(async move {
                if is_safe_callback_url(&cb).await {
                    let _ = client
                        .post(&cb)
                        .json(&sub)
                        .timeout(Duration::from_secs(20))
                        .send()
                        .await;
                }
            });
        }
    }
}

/// Publish a Qefro-signed crawl task into the CyberFly Iroh Gossip mesh: `POST /v1/crawl/publish`.
/// Strictly verifies Qefro Intel's whitelisted Ed25519 coordinator pubkey before gossiping.
/// Any free CyberFly node on the iroh mesh claims it, crawls from its IP, and gossips signed results back.
pub async fn crawl_publish_handler(Json(env): Json<PushTaskEnvelope>) -> impl IntoResponse {
    if let Err(reason) = verify_coordinator_task(&env.task, &env.coordinator_signature) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": reason, "code": "coordinator_unauthorized" })),
        );
    }
    let Some(mesh) = global_crawl_mesh() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "Iroh crawl mesh is not initialized", "code": "mesh_unavailable" })),
        );
    };

    let task_id = env.task.task_id.clone();
    let host_count = env.task.hosts.len();
    if let Some(ref cb) = env.task.callback_url {
        mesh.published_callbacks.insert(task_id.clone(), cb.clone());
    }

    let gossip_msg = CrawlJobGossip::TaskOffer {
        task: env.task,
        coordinator_signature: env.coordinator_signature,
    };
    let Ok(bytes) = serde_json::to_vec(&gossip_msg) else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "Failed to serialize crawl offer" })),
        );
    };

    // Broadcast to all connected CyberFly peers over `cyberfly-crawl-jobs-v1`
    let _ = mesh.jobs_outbound_tx.send(Bytes::from(bytes.clone()));
    // Also evaluate locally so this node can compete as a free worker too
    mesh.handle_job_gossip(&bytes);

    (
        StatusCode::ACCEPTED,
        Json(json!({
            "ok": true,
            "mode": "iroh-gossip",
            "task_id": task_id,
            "hosts": host_count,
            "topic": "cyberfly-crawl-jobs-v1",
        })),
    )
}

/// Fetch gossiped crawl result by `task_id`: `GET /v1/crawl/results/{task_id}`.
pub async fn crawl_result_handler(Path(task_id): Path<String>) -> impl IntoResponse {
    let Some(mesh) = global_crawl_mesh() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "Iroh crawl mesh is not initialized" })),
        );
    };
    let out = if let Some(res) = mesh.results_cache.get(&task_id) {
        (StatusCode::OK, Json(json!({ "status": "completed", "submission": res.value() })))
    } else {
        (StatusCode::ACCEPTED, Json(json!({ "status": "pending", "task_id": task_id })))
    };
    out
}

/// Direct synchronous single-node execution fallback: `POST /v1/crawl/task`.
/// Also strictly gated by the whitelisted Qefro Intel Ed25519 coordinator pubkey.
pub async fn crawl_task_handler(
    State(state): State<ApiV1State>,
    Json(env): Json<PushTaskEnvelope>,
) -> impl IntoResponse {
    if let Err(reason) = verify_coordinator_task(&env.task, &env.coordinator_signature) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": reason, "code": "coordinator_unauthorized" })),
        );
    }
    let client = build_http_client();
    let signed_response = execute_signed_task(&client, &state.signing_key, env.task, 12).await;
    (StatusCode::OK, Json(json!(signed_response)))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BusinessLocation {
    pub address: String,
    pub city: String,
    pub country: String,
    pub maps_url: String,
    pub geo_lat_lng: String,
}

fn json_str(v: Option<&serde_json::Value>) -> String {
    match v {
        Some(serde_json::Value::String(s)) => s.trim().to_string(),
        Some(serde_json::Value::Number(n)) => n.to_string(),
        Some(serde_json::Value::Object(map)) => map
            .get("name")
            .and_then(|x| x.as_str())
            .map(|s| s.trim().to_string())
            .unwrap_or_default(),
        _ => String::new(),
    }
}

fn walk_jsonld_location(val: &serde_json::Value, out: &mut BusinessLocation, depth: usize) {
    if depth > 6 {
        return;
    }
    match val {
        serde_json::Value::Array(arr) => {
            for item in arr {
                walk_jsonld_location(item, out, depth + 1);
            }
        }
        serde_json::Value::Object(map) => {
            if let Some(addr) = map.get("address") {
                if let Some(obj) = addr.as_object() {
                    if out.address.is_empty() {
                        let street = json_str(obj.get("streetAddress"));
                        let city = json_str(obj.get("addressLocality"));
                        let region = json_str(obj.get("addressRegion"));
                        let postal = json_str(obj.get("postalCode"));
                        let country = json_str(obj.get("addressCountry"));
                        let parts: Vec<String> = [street.as_str(), city.as_str(), region.as_str(), postal.as_str(), country.as_str()]
                            .iter()
                            .filter(|s| !s.is_empty())
                            .map(|s| s.to_string())
                            .collect();
                        if !parts.is_empty() {
                            out.address = parts.join(", ");
                        }
                        if out.city.is_empty() && !city.is_empty() {
                            out.city = city;
                        }
                        if out.country.is_empty() && !country.is_empty() {
                            out.country = if country.len() == 2 {
                                country.to_uppercase()
                            } else {
                                country
                            };
                        }
                    }
                } else if let Some(s) = addr.as_str() {
                    if out.address.is_empty() && !s.trim().is_empty() {
                        out.address = s.trim().to_string();
                    }
                }
            }
            if let Some(geo) = map.get("geo").and_then(|g| g.as_object()) {
                if out.geo_lat_lng.is_empty() {
                    let lat = json_str(geo.get("latitude"));
                    let lng = json_str(geo.get("longitude"));
                    if !lat.is_empty() && !lng.is_empty() {
                        out.geo_lat_lng = format!("{lat},{lng}");
                    }
                }
            }
            if out.maps_url.is_empty() {
                if let Some(has_map) = map.get("hasMap").and_then(|v| v.as_str()) {
                    let trimmed = has_map.trim();
                    if trimmed.starts_with("https://") && trimmed.contains("map") {
                        out.maps_url = trimmed.to_string();
                    }
                }
            }
            for k in ["@graph", "location", "mainEntity", "subOrganization", "department"] {
                if let Some(sub) = map.get(k) {
                    walk_jsonld_location(sub, out, depth + 1);
                }
            }
        }
        _ => {}
    }
}

pub fn extract_business_location(html: &str) -> BusinessLocation {
    static LD_RE: OnceLock<Regex> = OnceLock::new();
    static MAPS_RE: OnceLock<Regex> = OnceLock::new();
    static COORDS_RE: OnceLock<Regex> = OnceLock::new();

    let ld_re = LD_RE.get_or_init(|| {
        Regex::new(r#"(?is)<script[^>]*type=["']?application/ld\+json["']?[^>]*>(.*?)</script>"#)
            .expect("valid ld+json regex")
    });
    let maps_re = MAPS_RE.get_or_init(|| {
        Regex::new(r#"https?://(?:www\.|maps\.)?(?:google\.[a-z.]+/maps[^\s"'<>)]+|maps\.app\.goo\.gl/[^\s"'<>)]+|goo\.gl/maps/[^\s"'<>)]+)"#)
            .expect("valid maps url regex")
    });
    let coords_re = COORDS_RE.get_or_init(|| {
        Regex::new(r#"@(-?\d{1,3}\.\d+),(-?\d{1,3}\.\d+)"#).expect("valid coords regex")
    });

    let mut out = BusinessLocation::default();
    let sample = utf8_prefix(html, 250_000);

    for cap in ld_re.captures_iter(sample).take(8) {
        let raw = cap[1].trim();
        if raw.is_empty() {
            continue;
        }
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) {
            walk_jsonld_location(&val, &mut out, 0);
        }
        if !out.address.is_empty() && !out.geo_lat_lng.is_empty() && !out.maps_url.is_empty() {
            break;
        }
    }

    if out.maps_url.is_empty() {
        if let Some(m) = maps_re.find(sample) {
            let url = m.as_str().trim_end_matches([',', ';', '.']);
            out.maps_url = url.chars().take(280).collect();
        }
    }
    if out.geo_lat_lng.is_empty() && !out.maps_url.is_empty() {
        if let Some(c) = coords_re.captures(&out.maps_url) {
            out.geo_lat_lng = format!("{},{}", &c[1], &c[2]);
        }
    }

    out
}

fn decode_html_entities(input: &str) -> String {
    input
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
}

/// Extract a clean meta description only when its length meets Google Search snippet
/// quality guidelines (non-trivial >= 50 chars, not keyword-stuffed <= 320 chars,
/// trimmed on a word boundary to <= 160 chars).
pub fn extract_meta_description(html: &str) -> String {
    static META_NC_RE: OnceLock<Regex> = OnceLock::new();
    static META_CN_RE: OnceLock<Regex> = OnceLock::new();
    static OG_NC_RE: OnceLock<Regex> = OnceLock::new();
    static OG_CN_RE: OnceLock<Regex> = OnceLock::new();

    let meta_nc = META_NC_RE.get_or_init(|| {
        Regex::new(r#"(?is)<meta[^>]*name=["']?description["']?[^>]*content=["']([^"']+)["'][^>]*>"#)
            .expect("valid meta nc")
    });
    let meta_cn = META_CN_RE.get_or_init(|| {
        Regex::new(r#"(?is)<meta[^>]*content=["']([^"']+)["'][^>]*name=["']?description["']?[^>]*>"#)
            .expect("valid meta cn")
    });
    let og_nc = OG_NC_RE.get_or_init(|| {
        Regex::new(r#"(?is)<meta[^>]*property=["']?og:description["']?[^>]*content=["']([^"']+)["'][^>]*>"#)
            .expect("valid og nc")
    });
    let og_cn = OG_CN_RE.get_or_init(|| {
        Regex::new(r#"(?is)<meta[^>]*content=["']([^"']+)["'][^>]*property=["']?og:description["']?[^>]*>"#)
            .expect("valid og cn")
    });

    let sample = utf8_prefix(html, 80_000);
    let raw = meta_nc
        .captures(sample)
        .or_else(|| meta_cn.captures(sample))
        .or_else(|| og_nc.captures(sample))
        .or_else(|| og_cn.captures(sample))
        .map(|c| c[1].to_string())
        .unwrap_or_default();

    let cleaned = decode_html_entities(&raw)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let char_len = cleaned.chars().count();
    if !(50..=320).contains(&char_len) {
        return String::new();
    }
    if char_len <= 160 {
        return cleaned;
    }
    let truncated: String = cleaned.chars().take(160).collect();
    if let Some(pos) = truncated.rfind(' ') {
        if pos >= 80 {
            return format!("{}…", truncated[..pos].trim_end_matches([',', ';', '.']));
        }
    }
    format!("{}…", truncated.trim_end())
}

/// Live node crawl-mesh status: `GET /v1/crawl/status`.
pub async fn crawl_status_handler() -> impl IntoResponse {
    let whitelist: Vec<String> = whitelisted_coordinator_pubkeys().into_iter().collect();
    if let Some(mesh) = global_crawl_mesh() {
        (
            StatusCode::OK,
            Json(json!({
                "enabled": true,
                "transport": "iroh-gossip",
                "jobs_topic": "cyberfly-crawl-jobs-v1",
                "results_topic": "cyberfly-crawl-results-v1",
                "node_pubkey": mesh.node_pubkey,
                "active_tasks": mesh.active_tasks.load(Ordering::Relaxed),
                "max_concurrent_tasks": mesh.max_concurrent_tasks,
                "completed_tasks": mesh.completed_tasks.load(Ordering::Relaxed),
                "cached_results": mesh.results_cache.len(),
                "whitelisted_coordinators": whitelist,
            })),
        )
    } else {
        (
            StatusCode::OK,
            Json(json!({
                "enabled": false,
                "whitelisted_coordinators": whitelist,
            })),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_meta_description_enforces_google_snippet_length() {
        let too_short = r#"<meta name="description" content="Welcome to our shop">"#;
        assert_eq!(extract_meta_description(too_short), "");

        let good = r#"<meta name="description" content="Sri Balaji Book Shop in Ramanathapuram offering school textbooks, Tamil novels, competitive exam guides, and stationery.">"#;
        assert!(extract_meta_description(good).contains("Ramanathapuram"));
        assert!(extract_meta_description(good).chars().count() <= 160);

        let reversed_attr = r#"<meta content="Trusted independent bookstore in Ramanathapuram since 1984 with home delivery across Tamil Nadu." name="description">"#;
        assert!(extract_meta_description(reversed_attr).starts_with("Trusted independent bookstore"));

        let long_ok = format!(r#"<meta name="description" content="{}">"#, "book shop ramanathapuram ".repeat(9));
        let trimmed = extract_meta_description(&long_ok);
        assert!(!trimmed.is_empty() && trimmed.chars().count() <= 162);

        let spam_wall = format!(r#"<meta name="description" content="{}">"#, "keyword ".repeat(60));
        assert_eq!(extract_meta_description(&spam_wall), "");
    }

    #[test]
    fn extract_business_location_parses_jsonld_and_maps_links() {
        let html = r#"
        <html><head>
        <script type="application/ld+json">
        {"@context":"https://schema.org","@graph":[
          {"@type":"LocalBusiness","name":"Acme Coffee",
           "address":{"@type":"PostalAddress","streetAddress":"123 Main St","addressLocality":"Austin","addressRegion":"TX","postalCode":"78701","addressCountry":"us"},
           "geo":{"@type":"GeoCoordinates","latitude":30.2672,"longitude":-97.7431}}
        ]}
        </script>
        </head><body><a href="https://www.google.com/maps/place/Acme/@30.2672,-97.7431,15z">Find us</a></body></html>"#;
        let loc = extract_business_location(html);
        assert_eq!(loc.address, "123 Main St, Austin, TX, 78701, us");
        assert_eq!(loc.city, "Austin");
        assert_eq!(loc.country, "US");
        assert_eq!(loc.geo_lat_lng, "30.2672,-97.7431");
        assert!(loc.maps_url.contains("google.com/maps/place/Acme"));

        let maps_only = r#"<a href="https://maps.google.com/maps/@37.7749,-122.4194,14z">Map</a>"#;
        let loc2 = extract_business_location(maps_only);
        assert_eq!(loc2.geo_lat_lng, "37.7749,-122.4194");
        assert!(loc2.address.is_empty());

        let empty = extract_business_location("<html><body>Hello</body></html>");
        assert_eq!(empty, BusinessLocation::default());
    }

    #[test]
    fn spa_js_detection_matches_signals_without_copy_false_positives() {
        let vite_react = r#"<!doctype html><html><head><script type="module" src="/assets/index-abc123.js"></script></head><body><div id="root"></div></body></html>"#;
        assert!(is_spa_html(vite_react));
        let rich_ssr = format!(
            r#"<html><body><main>{}</main><script src="/theme.js"></script></body></html>"#,
            "High quality coffee beans roasted fresh daily in Austin Texas. ".repeat(15)
        );
        assert!(!is_spa_html(&rich_ssr));

        let html = r#"<html><head>
          <script src="https://cdn.shopify.com/s/files/theme.js"></script>
          <script src="/assets/jquery-3.7.1.min.js"></script>
          <script src="/assets/index-xyz.js"></script>
          <link href="https://static.acme.org/assets/app-main.js" rel="modulepreload">
          <script src="/assets/vendor-abc.js"></script>
          <script src="/assets/index-xyz.js.map"></script>
        </head><body><div id="root"></div></body></html>"#;
        let urls = extract_spa_script_urls(html, "https://www.acme.org/", "acme.org");
        assert_eq!(
            urls,
            vec![
                "https://www.acme.org/assets/index-xyz.js",
                "https://static.acme.org/assets/app-main.js",
                "https://www.acme.org/assets/vendor-abc.js",
            ]
        );
        assert!(!is_js_content_type("text/html; charset=utf-8", "https://a.com/assets/index.js"));
        assert!(is_js_content_type("application/javascript", "https://a.com/app.js"));

        let js = r#"
          const copy = "Magento WooCommerce Shopify PrestaShop g-container G-ANALYTICS server: nginx aw-wrapper";
          import "react-dom/client"; const v = "vite:preloadError";
          const db = "https://xyz.supabase.co/rest/v1";
          const pay = "https://js.stripe.com/v3";
          const chat = "https://widget.intercom.io/widget/abc";
          const ga = "G-AB12CD34EF";
          const mail = "hello@acmespa.org";
          const junk = "dev@test.com";
        "#;
        let mut detected = Vec::new();
        let mut chat_kinds = BTreeSet::new();
        let mut chat_providers = BTreeSet::new();
        let mut has_chat = "no".to_string();
        let mut pixels = Vec::new();
        let mut wa_phone = String::new();
        let mut social = Vec::new();
        let mut seen_soc = BTreeSet::new();
        let mut emails = BTreeSet::new();
        let mut email_source = String::new();
        scan_js_bundle_content(
            js, &mut detected, &mut chat_kinds, &mut chat_providers,
            &mut has_chat, &mut pixels, &mut wa_phone, &mut social,
            &mut seen_soc, &mut emails, &mut email_source,
        );
        for expected in ["react", "vite", "supabase", "stripe", "ga4"] {
            assert!(detected.contains(&expected.to_string()), "missing {expected} in {detected:?}");
        }
        for forbidden in ["magento", "woocommerce", "shopify", "prestashop", "nginx"] {
            assert!(!detected.contains(&forbidden.to_string()), "false positive {forbidden} in {detected:?}");
        }
        assert!(chat_providers.contains("intercom"));
        assert_eq!(has_chat, "yes");
        assert!(emails.contains("hello@acmespa.org") && !emails.contains("dev@test.com"));
        assert_eq!(email_source, "js_bundle");
    }
}
