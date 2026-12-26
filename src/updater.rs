use crate::config::{game_install_dir, load_installed_state, save_installed_state};
use crate::github::{download_file_with_progress, fetch_sha256_sums};
use crate::models::{GameEntry, GitHubRelease, InstalledGameState, LauncherConfig, ProgressUpdate, VerifyReport};
use semver::Version;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn is_newer_version(current: &str, remote_tag: &str) -> bool {
    let cur = current.trim_start_matches('v');
    let rem = remote_tag.trim_start_matches('v');
    match (Version::parse(cur), Version::parse(rem)) {
        (Ok(c), Ok(r)) => r > c,
        _ => cur != rem,
    }
}

pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

pub fn find_matching_asset<'a>(
    release: &'a GitHubRelease,
    pattern: &str,
) -> Option<&'a crate::models::GitHubAsset> {
    release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(pattern))
        .or_else(|| {
            release
                .assets
                .iter()
                .find(|a| a.name.to_ascii_lowercase().contains(&pattern.to_ascii_lowercase()))
        })
        .or_else(|| {
            release
                .assets
                .iter()
                .find(|a| a.name.ends_with(".zip") || a.name.ends_with(".exe"))
        })
}

pub fn install_or_update_game<F>(
    cfg: &LauncherConfig,
    game: &GameEntry,
    branch: &str,
    release: &GitHubRelease,
    mut on_progress: F,
) -> Result<InstalledGameState, String>
where
    F: FnMut(ProgressUpdate),
{
    let asset = find_matching_asset(release, &game.asset_pattern).ok_or_else(|| {
        format!(
            "Release {} has no matching asset for pattern '{}'",
            release.tag_name, game.asset_pattern
        )
    })?;

    let target_dir = game_install_dir(cfg, &game.id);
    fs::create_dir_all(&target_dir)
        .map_err(|e| format!("Failed to prepare game folder: {e}"))?;

    let temp_archive = target_dir.join(format!(".download-{}", asset.name));
    let asset_label = format!("Downloading {} ({})...", game.name, release.tag_name);

    download_file_with_progress(
        &asset.browser_download_url,
        &temp_archive,
        asset.size,
        |downloaded, total| {
            on_progress(ProgressUpdate {
                label: asset_label.clone(),
                downloaded,
                total,
            });
        },
    )?;

    // Verify archive SHA256 if sha256sums.txt was published with the release.
    let sums = fetch_sha256_sums(release);
    if let Some(expected_hash) = sums.get(&asset.name) {
        on_progress(ProgressUpdate {
            label: "Verifying checksum...".to_string(),
            downloaded: 1,
            total: 1,
        });
        let actual = sha256_file(&temp_archive)?;
        if actual != *expected_hash {
            let _ = fs::remove_file(&temp_archive);
            return Err(format!(
                "Checksum mismatch for {}: expected {}, got {}",
                asset.name, expected_hash, actual
            ));
        }
    }

    on_progress(ProgressUpdate {
        label: "Installing files...".to_string(),
        downloaded: 1,
        total: 1,
    });

    // Clear old files except temp archive before extracting fresh release.
    if let Ok(entries) = fs::read_dir(&target_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path == temp_archive {
                continue;
            }
            if path.is_dir() {
                let _ = fs::remove_dir_all(&path);
            } else {
                let _ = fs::remove_file(&path);
            }
        }
    }

    let mut file_hashes = HashMap::new();
    if asset.name.to_ascii_lowercase().ends_with(".zip") {
        extract_zip(&temp_archive, &target_dir, &mut file_hashes)?;
        let _ = fs::remove_file(&temp_archive);
    } else {
        let dest = target_dir.join(&game.executable);
        fs::rename(&temp_archive, &dest)
            .map_err(|e| format!("Failed to move downloaded executable: {e}"))?;
        let hash = sha256_file(&dest)?;
        file_hashes.insert(game.executable.clone(), hash);
    }

    let state = InstalledGameState {
        game_id: game.id.clone(),
        version_tag: release.tag_name.clone(),
        branch: branch.to_string(),
        asset_name: asset.name.clone(),
        file_hashes,
    };
    save_installed_state(cfg, &state)?;
    Ok(state)
}

fn extract_zip(
    zip_path: &Path,
    dest_dir: &Path,
    file_hashes: &mut HashMap<String, String>,
) -> Result<(), String> {
    let file = File::open(zip_path).map_err(|e| format!("Failed to open zip: {e}"))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("Failed to read zip archive: {e}"))?;

    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("Failed to read zip entry {i}: {e}"))?;
        let Some(rel_path) = entry.enclosed_name().map(PathBuf::from) else {
            continue;
        };
        let out_path = dest_dir.join(&rel_path);
        if entry.is_dir() {
            fs::create_dir_all(&out_path)
                .map_err(|e| format!("Failed to create dir {}: {e}", out_path.display()))?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed to create parent dir: {e}"))?;
            }
            let mut out_file = File::create(&out_path)
                .map_err(|e| format!("Failed to create {}: {e}", out_path.display()))?;
            io::copy(&mut entry, &mut out_file)
                .map_err(|e| format!("Failed to extract {}: {e}", out_path.display()))?;
            let hash = sha256_file(&out_path)?;
            file_hashes.insert(
                rel_path.to_string_lossy().replace('\\', "/"),
                hash,
            );
        }
    }
    Ok(())
}

pub fn verify_game_files(cfg: &LauncherConfig, game_id: &str) -> Result<VerifyReport, String> {
    let state = load_installed_state(cfg, game_id)
        .ok_or_else(|| "Game is not installed.".to_string())?;
    let base = game_install_dir(cfg, game_id);

    let mut ok_count = 0usize;
    let mut missing = Vec::new();
    let mut corrupted = Vec::new();

    for (rel, expected) in &state.file_hashes {
        let path = base.join(rel);
        if !path.exists() {
            missing.push(rel.clone());
            continue;
        }
        match sha256_file(&path) {
            Ok(actual) if actual == *expected => ok_count += 1,
            _ => corrupted.push(rel.clone()),
        }
    }

    Ok(VerifyReport {
        ok_count,
        missing,
        corrupted,
    })
}

pub fn uninstall_game(cfg: &LauncherConfig, game_id: &str) -> Result<(), String> {
    let dir = game_install_dir(cfg, game_id);
    if dir.exists() {
        fs::remove_dir_all(&dir).map_err(|e| format!("Failed to remove {}: {e}", dir.display()))?;
    }
    Ok(())
}

pub fn self_update_launcher<F>(
    release: &GitHubRelease,
    asset_pattern: &str,
    mut on_progress: F,
) -> Result<(), String>
where
    F: FnMut(ProgressUpdate),
{
    let asset = find_matching_asset(release, asset_pattern)
        .ok_or_else(|| format!("Launcher release {} has no matching binary asset.", release.tag_name))?;

    let current_exe =
        std::env::current_exe().map_err(|e| format!("Cannot locate current executable: {e}"))?;
    let parent = current_exe
        .parent()
        .ok_or_else(|| "Current executable has no parent directory.".to_string())?;

    let new_exe = parent.join("sub-studio-launcher.new.exe");
    let old_exe = parent.join("sub-studio-launcher.old.exe");

    let label = format!("Downloading Launcher {}...", release.tag_name);
    download_file_with_progress(
        &asset.browser_download_url,
        &new_exe,
        asset.size,
        |downloaded, total| {
            on_progress(ProgressUpdate {
                label: label.clone(),
                downloaded,
                total,
            });
        },
    )?;

    let sums = fetch_sha256_sums(release);
    if let Some(expected_hash) = sums.get(&asset.name) {
        let actual = sha256_file(&new_exe)?;
        if actual != *expected_hash {
            let _ = fs::remove_file(&new_exe);
            return Err("Launcher update failed SHA256 checksum verification.".to_string());
        }
    }

    if old_exe.exists() {
        let _ = fs::remove_file(&old_exe);
    }

    // On Windows, a running executable can be renamed out of the way, replaced, and relaunched.
    fs::rename(&current_exe, &old_exe)
        .map_err(|e| format!("Failed to stage current executable: {e}"))?;

    if let Err(e) = fs::rename(&new_exe, &current_exe) {
        let _ = fs::rename(&old_exe, &current_exe);
        return Err(format!("Failed to install updated executable: {e}"));
    }

    Command::new(&current_exe)
        .arg("--cleanup-old-exe")
        .spawn()
        .map_err(|e| format!("Updated binary installed, but relaunch failed: {e}"))?;

    std::process::exit(0);
}

pub fn cleanup_old_exe_if_present() {
    if let Ok(current_exe) = std::env::current_exe() {
        if let Some(parent) = current_exe.parent() {
            let old_exe = parent.join("sub-studio-launcher.old.exe");
            if old_exe.exists() {
                let _ = fs::remove_file(old_exe);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_semver_tags() {
        assert!(is_newer_version("0.1.0", "v0.2.0"));
        assert!(!is_newer_version("0.2.0", "v0.2.0"));
        assert!(!is_newer_version("0.3.0", "v0.2.9"));
    }
}
