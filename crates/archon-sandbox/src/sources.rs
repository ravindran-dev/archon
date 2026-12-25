use std::collections::BTreeMap;
use std::io;
use std::os::unix::fs::chown;

use tempfile::TempDir;

pub(crate) const MAX_SOURCE_METADATA: u64 = 512 * 1024;

pub(crate) fn download_recipe(metadata: &str) -> Result<Option<String>, String> {
    let mut arrays = BTreeMap::<&str, Vec<&str>>::new();
    for line in metadata.lines() {
        let Some((key, source)) = line.trim().split_once(" = ") else {
            continue;
        };
        if key == "pkgname" {
            break;
        }
        if key != "source"
            && !key.strip_prefix("source_").is_some_and(|arch| {
                !arch.is_empty()
                    && arch
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            })
        {
            continue;
        }
        let (alias, location) = source
            .split_once("::")
            .map_or((None, source), |(name, url)| (Some(name), url));
        let Some((protocol, remote)) = location.split_once("://") else {
            if location.starts_with("bzr+lp:") {
                return Err("unsupported remote source protocol bzr+lp".into());
            }
            continue;
        };
        // Makepkg can resolve file transports later within the offline build.
        if protocol == "file" || protocol.ends_with("+file") {
            continue;
        }
        if !matches!(
            protocol,
            "https"
                | "http"
                | "ftp"
                | "ftps"
                | "git"
                | "git+https"
                | "git+http"
                | "hg+https"
                | "hg+http"
                | "svn+https"
                | "svn+http"
                | "bzr+https"
                | "bzr+http"
                | "fossil+https"
                | "fossil+http"
        ) {
            return Err(format!("unsupported remote source protocol {protocol:?}"));
        }
        let file = alias.unwrap_or_else(|| {
            let path = if protocol.contains('+') || protocol == "git" {
                remote
                    .split(['?', '#'])
                    .next()
                    .unwrap_or(remote)
                    .trim_end_matches('/')
            } else {
                remote
            };
            let file = path.rsplit('/').next().unwrap_or_default();
            if protocol == "git" || protocol.starts_with("git+") {
                file.split(".git").next().unwrap_or_default()
            } else {
                file
            }
        });
        if remote.split('/').next().is_none_or(str::is_empty)
            || !remote.contains('/')
            || file.is_empty()
            || matches!(file, "." | "..")
            || file.starts_with('-')
            || file.contains('/')
            || file.bytes().any(|byte| byte.is_ascii_control())
            || source.bytes().any(|byte| byte.is_ascii_control())
        {
            return Err("invalid remote source path or filename".into());
        }
        arrays.entry(key).or_default().push(source);
    }
    let mut recipe =
        String::from("pkgname=archon-source-fetch\npkgver=1\npkgrel=1\narch=(\"$CARCH\")\n");
    for (key, entries) in arrays {
        recipe.push_str(key);
        recipe.push_str("=(");
        for entry in entries {
            recipe.push('\'');
            recipe.push_str(&entry.replace('\'', "'\\''"));
            recipe.push_str("' ");
        }
        recipe.push_str(")\n");
    }
    Ok(Some(recipe))
}

/// Keep the fetcher's recipe and HOME away from the package checkout. The
/// real makepkg will see the downloaded files via its private SRCDEST bind.
pub(crate) fn create_workspace(recipe: &str, identity: Option<(u32, u32)>) -> io::Result<TempDir> {
    let workspace = tempfile::Builder::new()
        .prefix("archon-fetch-")
        .tempdir_in("/var/tmp")?;
    let sources = workspace.path().join("sources");
    std::fs::create_dir(&sources)?;
    let config = workspace.path().join("PKGBUILD");
    std::fs::write(&config, recipe)?;
    if let Some((uid, gid)) = identity {
        // Publish the new directory to the unprivileged builder only after
        // finishing all privileged operations on its children.
        chown(&config, Some(uid), Some(gid))?;
        chown(&sources, Some(uid), Some(gid))?;
        chown(workspace.path(), Some(uid), Some(gid))?;
    }
    Ok(workspace)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_preserves_arch_arrays_and_quotes_untrusted_strings() {
        let recipe = download_recipe(
            "pkgbase = app\n source = local.patch\n source_x86_64 = foo::https://example.test/a'b\n pkgname = app\n",
        ).unwrap().unwrap();
        assert!(recipe.contains("source_x86_64=('foo::https://example.test/a'\\''b' )"));
        assert!(!recipe.contains("local.patch"));
    }

    #[test]
    fn unsafe_names_and_unapproved_transports_are_rejected() {
        for source in [
            "../unexpected::https://example.test/file",
            "https://example.test/..",
            "git+ssh://example.test/project",
        ] {
            assert!(
                download_recipe(&format!("source = {source}")).is_err(),
                "{source}"
            );
        }
    }
}
