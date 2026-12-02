use crate::engine::parse_content_disposition_filename;
use anyhow::{anyhow, Result};
use regex::Regex;
use reqwest::Client;
use std::collections::HashMap;
use url::Url;

pub struct GDriveResolved {
    pub direct_url: String,
    pub filename: String,
    pub total_bytes: Option<u64>,
    pub headers: HashMap<String, String>,
}

pub fn is_gdrive_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("drive.google.com")
        || lower.contains("drive.usercontent.google.com")
        || lower.contains("docs.google.com")
}

pub fn extract_file_id(url: &str) -> Option<String> {
    let re_d = Regex::new(r"/file/d/([a-zA-Z0-9_-]{10,})").ok()?;
    if let Some(cap) = re_d.captures(url) {
        return Some(cap[1].to_string());
    }
    if let Ok(parsed) = Url::parse(url) {
        for (k, v) in parsed.query_pairs() {
            if k == "id" && v.len() >= 10 {
                return Some(v.to_string());
            }
        }
    }
    None
}

pub async fn resolve_gdrive(url: &str, headers: &HashMap<String, String>) -> Result<GDriveResolved> {
    // Handle Google Docs/Sheets/Slides export URLs cleanly
    if url.contains("docs.google.com/document/d/") {
        if let Some(cap) = Regex::new(r"/document/d/([a-zA-Z0-9_-]+)")?.captures(url) {
            let export = format!("https://docs.google.com/document/d/{}/export?format=pdf", &cap[1]);
            return Ok(GDriveResolved {
                direct_url: export,
                filename: format!("document_{}.pdf", &cap[1]),
                total_bytes: None,
                headers: headers.clone(),
            });
        }
    }
    if url.contains("docs.google.com/spreadsheets/d/") {
        if let Some(cap) = Regex::new(r"/spreadsheets/d/([a-zA-Z0-9_-]+)")?.captures(url) {
            let export = format!("https://docs.google.com/spreadsheets/d/{}/export?format=xlsx", &cap[1]);
            return Ok(GDriveResolved {
                direct_url: export,
                filename: format!("spreadsheet_{}.xlsx", &cap[1]),
                total_bytes: None,
                headers: headers.clone(),
            });
        }
    }

    let file_id = extract_file_id(url).ok_or_else(|| anyhow!("Could not extract Google Drive file ID"))?;

    let client = Client::builder()
        .cookie_store(true)
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36")
        .redirect(reqwest::redirect::Policy::limited(10))
        .build()?;

    let mut req_headers = reqwest::header::HeaderMap::new();
    for (k, v) in headers {
        if let (Ok(hn), Ok(hv)) = (
            reqwest::header::HeaderName::from_bytes(k.as_bytes()),
            reqwest::header::HeaderValue::from_str(v),
        ) {
            req_headers.insert(hn, hv);
        }
    }

    // Try direct usercontent endpoint first (works for small AND large public files with confirm=t)
    let first_url = format!(
        "https://drive.usercontent.google.com/download?id={}&export=download&confirm=t",
        file_id
    );
    let resp = client.get(&first_url).headers(req_headers.clone()).send().await?;

    let ctype = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    if !ctype.contains("text/html") {
        let final_url = resp.url().to_string();
        let filename = resp
            .headers()
            .get("content-disposition")
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_disposition_filename)
            .unwrap_or_else(|| format!("gdrive_{}", file_id));
        let total = resp.content_length();
        return Ok(GDriveResolved {
            direct_url: final_url,
            filename,
            total_bytes: total,
            headers: headers.clone(),
        });
    }

    // Parse HTML virus-scan warning page / download-form hidden inputs
    let html = resp.text().await?;

    // Fallback check drive.google.com/uc if usercontent returned empty/error
    let html = if !html.contains("download-form") && !html.contains("confirm") {
        let uc_url = format!("https://drive.google.com/uc?export=download&id={}", file_id);
        let r2 = client.get(&uc_url).headers(req_headers.clone()).send().await?;
        let ct2 = r2
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !ct2.contains("text/html") {
            let final_url = r2.url().to_string();
            let filename = r2
                .headers()
                .get("content-disposition")
                .and_then(|v| v.to_str().ok())
                .and_then(parse_content_disposition_filename)
                .unwrap_or_else(|| format!("gdrive_{}", file_id));
            return Ok(GDriveResolved {
                direct_url: final_url,
                filename,
                total_bytes: r2.content_length(),
                headers: headers.clone(),
            });
        }
        r2.text().await?
    } else {
        html
    };

    let filename_from_html = Regex::new(r#"class="uc-name-size"[^>]*>\s*<a[^>]*>([^<]+)</a>"#)
        .ok()
        .and_then(|re| re.captures(&html))
        .map(|c| html_unescape(c[1].trim()));

    let action_url = Regex::new(r#"<form[^>]+id="download-form"[^>]+action="([^"]+)""#)
        .ok()
        .and_then(|re| re.captures(&html))
        .map(|c| html_unescape(&c[1]))
        .unwrap_or_else(|| "https://drive.usercontent.google.com/download".to_string());

    let mut params: Vec<(String, String)> = Vec::new();
    let tag_re = Regex::new(r#"<input\b([^>]+)>"#)?;
    let name_re = Regex::new(r#"name="([^"]+)""#)?;
    let val_re = Regex::new(r#"value="([^"]*)""#)?;
    for cap in tag_re.captures_iter(&html) {
        let attrs = &cap[1];
        if !attrs.contains("type=\"hidden\"") && !attrs.contains("type='hidden'") {
            continue;
        }
        if let Some(nc) = name_re.captures(attrs) {
            let val = val_re
                .captures(attrs)
                .map(|v| html_unescape(&v[1]))
                .unwrap_or_default();
            params.push((nc[1].to_string(), val));
        }
    }
    if params.is_empty() {
        params.push(("id".into(), file_id.clone()));
        params.push(("export".into(), "download".into()));
        params.push(("confirm".into(), "t".into()));
    }

    let mut parsed_action = Url::parse(&action_url)?;
    {
        let mut qp = parsed_action.query_pairs_mut();
        for (k, v) in &params {
            qp.append_pair(k, v);
        }
    }

    let confirmed_url = parsed_action.to_string();
    let resp_final = client
        .get(&confirmed_url)
        .headers(req_headers)
        .header("Range", "bytes=0-0")
        .send()
        .await?;

    let ctype_final = resp_final
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ctype_final.contains("text/html") {
        return Err(anyhow!("Google Drive requires sign-in or quota exceeded for this file. Try downloading via Browser Extension while signed in."));
    }

    let filename = resp_final
        .headers()
        .get("content-disposition")
        .and_then(|v| v.to_str().ok())
        .and_then(parse_content_disposition_filename)
        .or(filename_from_html)
        .unwrap_or_else(|| format!("gdrive_{}", file_id));

    let total_bytes = resp_final
        .headers()
        .get("content-range")
        .and_then(|v| v.to_str().ok())
        .and_then(|cr| cr.rsplit_once('/'))
        .and_then(|(_, t)| t.trim().parse::<u64>().ok())
        .or_else(|| resp_final.content_length());

    Ok(GDriveResolved {
        direct_url: resp_final.url().to_string(),
        filename,
        total_bytes,
        headers: headers.clone(),
    })
}

fn html_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}
