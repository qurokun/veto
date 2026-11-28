use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

pub fn domain(input: &str) -> Result<String> {
    let host = input
        .strip_suffix('.')
        .unwrap_or(input)
        .to_ascii_lowercase();
    let valid_label = |s: &str| {
        !s.is_empty()
            && s.len() <= 63
            && !s.starts_with('-')
            && !s.ends_with('-')
            && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
    };
    let last = host.rsplit('.').next().unwrap_or("");
    ensure!(
        host.len() <= 253 && host.split('.').all(valid_label),
        "expected a DNS hostname (use punycode for international domains)"
    );
    ensure!(
        !last.bytes().all(|b| b.is_ascii_digit())
            && !last
                .strip_prefix("0x")
                .is_some_and(|s| s.bytes().all(|b| b.is_ascii_hexdigit())),
        "IP literals are unsupported"
    );
    Ok(host)
}

/// Normalize a user-entered rule. Proxy requests and persisted rules still use strict DNS names.
pub fn site_domain(input: &str) -> Result<String> {
    const INVALID: &str = "Enter a domain name or a URL starting with http:// or https://.";
    let input = input.trim();
    let Some((scheme, rest)) = input.split_once("://") else {
        return domain(input).map_err(|_| anyhow::anyhow!(INVALID));
    };
    ensure!(
        (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
            && !rest.starts_with(['/', '?', '#'])
            && !input.contains('\\')
            && !input.chars().any(char::is_control),
        INVALID
    );
    let url = url::Url::parse(input).map_err(|_| anyhow::anyhow!(INVALID))?;
    let Some(url::Host::Domain(host)) = url.host() else {
        bail!("Enter a domain name. IP addresses are unsupported.");
    };
    domain(host).map_err(|_| anyhow::anyhow!(INVALID))
}

pub fn matched<'a>(rules: &'a BTreeSet<String>, mut host: &str) -> Option<&'a str> {
    loop {
        if let Some(rule) = rules.get(host) {
            return Some(rule);
        }
        host = host.split_once('.')?.1;
    }
}

#[derive(Clone)]
pub struct Store(PathBuf);
impl Store {
    pub fn open(dir: &Path) -> Result<Self> {
        fs::create_dir_all(dir)?;
        let store = Self(dir.to_owned());
        let _lock = store.lock()?;
        if !store.path().try_exists()? {
            store.write(&BTreeSet::new())?;
        }
        Ok(store)
    }
    fn path(&self) -> PathBuf {
        self.0.join("domains.txt")
    }
    fn lock(&self) -> Result<File> {
        let f = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.0.join("rules.lock"))?;
        fs2::FileExt::lock_exclusive(&f)?;
        Ok(f)
    }
    pub fn read(&self) -> Result<BTreeSet<String>> {
        fs::read_to_string(self.path())
            .context("cannot read site rules")?
            .lines()
            .map(domain)
            .collect()
    }
    fn write(&self, rules: &BTreeSet<String>) -> Result<()> {
        let mut tmp = NamedTempFile::new_in(&self.0)?;
        for rule in rules {
            writeln!(tmp, "{rule}")?;
        }
        tmp.as_file().sync_all()?;
        tmp.persist(self.path())?;
        Ok(())
    }
    pub fn update(&self, input: &str, block: bool) -> Result<String> {
        let host = site_domain(input)?;
        let _lock = self.lock()?;
        let mut rules = self.read()?;
        let changed = if block {
            rules.insert(host.clone())
        } else {
            rules.remove(&host)
        };
        if changed {
            self.write(&rules)?;
        }
        if !block && let Some(parent) = matched(&rules, &host) {
            bail!("{host} is still blocked by {parent}");
        }
        Ok(host)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn matches_whole_labels_and_reports_most_specific_rule() {
        let rules = BTreeSet::from(["example.com".into(), "media.example.com".into()]);
        assert_eq!(matched(&rules, "example.com"), Some("example.com"));
        assert_eq!(
            matched(&rules, "a.media.example.com"),
            Some("media.example.com")
        );
        assert_eq!(matched(&rules, "notexample.com"), None);
        assert_eq!(matched(&rules, "example.com.evil.test"), None);
    }
}
