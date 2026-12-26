use crate::models::{GameCatalog, GitHubBranch, GitHubRelease};
use reqwest::blocking::Client;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

const EMBEDDED_CATALOG: &str = include_str!("../games.json");
pub const CATALOG_RAW_URL: &str =
    "https://raw.githubusercontent.com/subnitrates/sub-studio-launcher/main/games.json";

pub fn http_client() -> Result<Client, String> {
    Client::builder()
        .user_agent(format!(
            "SubStudioLauncher/{}",
            env!("CARGO_PKG_VERSION")
        ))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("Failed to build HTTP client: {e}"))
}

pub fn download_client() -> Result<Client, String> {
    Client::builder()
        .user_agent(format!(
            "SubStudioLauncher/{}",
            env!("CARGO_PKG_VERSION")
        ))
        .connect_timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| format!("Failed to build download client: {e}"))
}

pub fn fetch_catalog() -> (GameCatalog, Option<String>) {
    let fallback: GameCatalog =
        serde_json::from_str(EMBEDDED_CATALOG).expect("Embedded games.json must be valid JSON");

    let client = match http_client() {
        Ok(c) => c,
        Err(e) => return (fallback, Some(e)),
    };

    match client.get(CATALOG_RAW_URL).send() {
        Ok(resp) if resp.status().is_success() => match resp.json::<GameCatalog>() {
            Ok(catalog) => (catalog, None),
            Err(e) => (
                fallback,
                Some(format!("Remote catalog parse error (using bundled): {e}")),
            ),
        },
        Ok(resp) => (
            fallback,
            Some(format!(
                "Remote catalog HTTP {} (using bundled)",
                resp.status()
            )),
        ),
        Err(e) => (
            fallback,
            Some(format!("Offline or catalog unreachable (using bundled): {e}")),
        ),
    }
}

pub fn sanitize_branch_tag(branch: &str) -> String {
    let cleaned: String = branch
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect();
    format!("branch-{cleaned}")
}

pub fn fetch_branches(repo: &str, default_branch: &str) -> Result<Vec<String>, String> {
    let client = http_client()?;
    let url = format!("https://api.github.com/repos/{repo}/branches?per_page=100");
    let resp = client
        .get(&url)
        .send()
        .map_err(|e| format!("Failed to fetch branches for {repo}: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!(
            "GitHub branches API returned HTTP {} for {repo}",
            resp.status()
        ));
    }

    let raw: Vec<GitHubBranch> = resp
        .json()
        .map_err(|e| format!("Failed to parse branches for {repo}: {e}"))?;

    let mut names: Vec<String> = raw.into_iter().map(|b| b.name).collect();
    if let Some(pos) = names.iter().position(|n| n == default_branch) {
        let def = names.remove(pos);
        names.insert(0, def);
    } else if names.is_empty() {
        names.push(default_branch.to_string());
    }
    Ok(names)
}

pub fn fetch_release_for_branch(
    repo: &str,
    branch: &str,
    default_branch: &str,
) -> Result<Option<GitHubRelease>, String> {
    let client = http_client()?;
    let url = format!("https://api.github.com/repos/{repo}/releases?per_page=50");
    let resp = client
        .get(&url)
        .send()
        .map_err(|e| format!("Failed to fetch releases for {repo}: {e}"))?;

    if resp.status().as_u16() == 404 {
        return Ok(None);
    }
    if !resp.status().is_success() {
        return Err(format!(
            "GitHub releases API returned HTTP {} for {repo}",
            resp.status()
        ));
    }

    let releases: Vec<GitHubRelease> = resp
        .json()
        .map_err(|e| format!("Failed to parse releases for {repo}: {e}"))?;

    if branch == default_branch {
        // Stable channel: prefer latest non-prerelease release.
        let stable = releases.into_iter().find(|r| !r.prerelease);
        Ok(stable)
    } else {
        // Beta branch channel: match release tagged `branch-<sanitized>` (or exact branch name).
        let expected_tag = sanitize_branch_tag(branch);
        let found = releases
            .into_iter()
            .find(|r| r.tag_name == expected_tag || r.tag_name == branch);
        Ok(found)
    }
}

pub fn fetch_sha256_sums(release: &GitHubRelease) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Some(asset) = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("sha256sums.txt"))
    else {
        return map;
    };

    let Ok(client) = http_client() else {
        return map;
    };
    let Ok(resp) = client.get(&asset.browser_download_url).send() else {
        return map;
    };
    let Ok(text) = resp.text() else {
        return map;
    };

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        if let (Some(hash), Some(filename)) = (parts.next(), parts.next()) {
            let clean_name = filename.trim_start_matches('*').to_string();
            map.insert(clean_name, hash.to_ascii_lowercase());
        }
    }
    map
}

pub fn download_file_with_progress<F>(
    url: &str,
    dest: &Path,
    expected_size: u64,
    mut on_progress: F,
) -> Result<(), String>
where
    F: FnMut(u64, u64),
{
    let client = download_client()?;
    let mut resp = client
        .get(url)
        .send()
        .map_err(|e| format!("Download request failed: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("Download returned HTTP {}", resp.status()));
    }

    let total = resp.content_length().unwrap_or(expected_size);
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create download directory: {e}"))?;
    }

    let mut file = File::create(dest).map_err(|e| format!("Failed to create file: {e}"))?;
    let mut buf = [0u8; 64 * 1024];
    let mut downloaded: u64 = 0;

    loop {
        let n = resp
            .read(&mut buf)
            .map_err(|e| format!("Error reading download stream: {e}"))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])
            .map_err(|e| format!("Error writing downloaded data: {e}"))?;
        downloaded += n as u64;
        on_progress(downloaded, total);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_branch_names() {
        assert_eq!(sanitize_branch_tag("feat/new-map"), "branch-feat-new-map");
        assert_eq!(sanitize_branch_tag("beta_1.0"), "branch-beta_1.0");
    }
}
