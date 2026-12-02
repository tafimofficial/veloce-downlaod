use crate::models::MediaOption;
use anyhow::Result;
use regex::Regex;
use reqwest::Client;
use serde::Deserialize;
use std::collections::HashMap;
use url::Url;

pub struct GitHubResolved {
    pub direct_url: String,
    pub filename: String,
    pub options: Vec<MediaOption>,
}

pub fn is_github_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("github.com")
        || lower.contains("raw.githubusercontent.com")
        || lower.contains("gist.github.com")
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    zipball_url: Option<String>,
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    size: u64,
    browser_download_url: String,
}

pub async fn resolve_github(url: &str, headers: &HashMap<String, String>) -> Result<GitHubResolved> {
    let parsed = Url::parse(url)?;
    let host = parsed.host_str().unwrap_or("");
    let path = parsed.path();

    // 1. Blob URL -> raw.githubusercontent.com
    if host.eq_ignore_ascii_case("github.com") {
        if let Some(cap) = Regex::new(r"^/([^/]+)/([^/]+)/blob/(.+)$")?.captures(path) {
            let raw_url = format!(
                "https://raw.githubusercontent.com/{}/{}/{}",
                &cap[1], &cap[2], &cap[3]
            );
            let filename = cap[3].rsplit('/').next().unwrap_or("file").to_string();
            return Ok(GitHubResolved {
                direct_url: raw_url,
                filename,
                options: Vec::new(),
            });
        }

        // 2. Direct release asset or archive zip -> ready for Range download
        if path.contains("/releases/download/") || path.contains("/archive/") {
            let filename = path.rsplit('/').next().unwrap_or("archive.zip").to_string();
            return Ok(GitHubResolved {
                direct_url: url.to_string(),
                filename,
                options: Vec::new(),
            });
        }

        // 3. GitHub Releases page -> fetch release assets via GitHub REST API!
        if let Some(cap) = Regex::new(r"^/([^/]+)/([^/]+)/releases(?:/tag/([^/]+)|/latest)?/?$")?
            .captures(path)
        {
            let owner = &cap[1];
            let repo = &cap[2];
            let api_url = match cap.get(3) {
                Some(tag) => format!(
                    "https://api.github.com/repos/{}/{}/releases/tags/{}",
                    owner,
                    repo,
                    tag.as_str()
                ),
                None => format!(
                    "https://api.github.com/repos/{}/{}/releases/latest",
                    owner, repo
                ),
            };
            let client = Client::builder()
                .user_agent("VeloceDM/1.0")
                .build()?;
            if let Ok(resp) = client.get(&api_url).send().await {
                if resp.status().is_success() {
                    if let Ok(rel) = resp.json::<GhRelease>().await {
                        let mut options = Vec::new();
                        for (idx, asset) in rel.assets.iter().enumerate() {
                            let ext = asset
                                .name
                                .rsplit('.')
                                .next()
                                .unwrap_or("bin")
                                .to_string();
                            options.push(MediaOption {
                                id: format!("gh_asset_{}", idx),
                                label: format!("{} ({:.2} MB)", asset.name, asset.size as f64 / 1_048_576.0),
                                video_url: asset.browser_download_url.clone(),
                                audio_url: None,
                                hls_url: None,
                                ext,
                                total_bytes: Some(asset.size),
                                video_bytes: Some(asset.size),
                                audio_bytes: None,
                                needs_merge: false,
                                transcode_mp3: false,
                                headers: headers.clone(),
                                quality_rank: 1000 - idx as u32,
                            });
                        }
                        if let Some(zip) = rel.zipball_url {
                            options.push(MediaOption {
                                id: "gh_source_zip".into(),
                                label: format!("Source code ({}.zip)", rel.tag_name),
                                video_url: zip,
                                audio_url: None,
                                hls_url: None,
                                ext: "zip".into(),
                                total_bytes: None,
                                video_bytes: None,
                                audio_bytes: None,
                                needs_merge: false,
                                transcode_mp3: false,
                                headers: headers.clone(),
                                quality_rank: 10,
                            });
                        }
                        if let Some(first) = options.first() {
                            let first_name = rel
                                .assets
                                .first()
                                .map(|a| a.name.clone())
                                .unwrap_or_else(|| format!("{}-{}.zip", repo, rel.tag_name));
                            return Ok(GitHubResolved {
                                direct_url: first.video_url.clone(),
                                filename: first_name,
                                options,
                            });
                        }
                    }
                }
            }
        }

        // 4. Repository root URL -> offer main/master ZIP archive
        if let Some(cap) = Regex::new(r"^/([^/]+)/([^/]+)/?$")?.captures(path) {
            let owner = &cap[1];
            let repo = cap[2].trim_end_matches(".git");
            // Check default branch via GitHub API
            let client = Client::builder().user_agent("VeloceDM/1.0").build()?;
            let mut default_branch = "main".to_string();
            if let Ok(resp) = client
                .get(format!("https://api.github.com/repos/{}/{}", owner, repo))
                .send()
                .await
            {
                if let Ok(json) = resp.json::<serde_json::Value>().await {
                    if let Some(b) = json.get("default_branch").and_then(|v| v.as_str()) {
                        default_branch = b.to_string();
                    }
                }
            }
            let zip_url = format!(
                "https://github.com/{}/{}/archive/refs/heads/{}.zip",
                owner, repo, default_branch
            );
            return Ok(GitHubResolved {
                direct_url: zip_url,
                filename: format!("{}-{}.zip", repo, default_branch),
                options: Vec::new(),
            });
        }
    }

    let filename = path
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("github_download")
        .to_string();
    Ok(GitHubResolved {
        direct_url: url.to_string(),
        filename,
        options: Vec::new(),
    })
}
