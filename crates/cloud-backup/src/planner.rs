//! Deterministic diff for one target. A complete inventory can invalidate
//! stale confirmations. Names and lengths alone can never create one.

use std::collections::{BTreeMap, HashSet};

use crate::{CloudConfig, CloudEntry, CloudError, Master, Result};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Trigger {
    #[default]
    Automatic,
    Manual,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pause {
    Metered,
    Quota { available_bytes: u64 },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BackupPlan {
    pub upload: Vec<Master>,
    pub verified: Vec<Master>,
    /// Present with matching length, but still needs a provider check.
    pub verify: Vec<Master>,
    /// Previously confirmed objects absent or wrong-sized in a full listing.
    pub invalidate: Vec<String>,
    /// FLAC payload bytes, excluding metadata and any repairs after verify.
    pub bytes_remaining: u64,
    pub pause: Option<Pause>,
    pub config: CloudConfig,
}

impl BackupPlan {
    /// Includes only files eligible for transfer under the current policy.
    pub fn ready_uploads(&self) -> impl Iterator<Item = &Master> {
        self.upload.iter().filter(move |_| self.pause.is_none())
    }

    /// Pass None for an unavailable inventory, never a partial or failed list.
    /// The plan retains the queue for display when paused. Only execute it
    /// when pause is None. Replan on a network or quota change.
    pub fn new(
        local: &[Master],
        confirmed: &HashSet<String>,
        inventory: Option<&[CloudEntry]>,
        available_bytes: Option<u64>,
        config: CloudConfig,
        trigger: Trigger,
    ) -> Result<Self> {
        let mut plan = Self { config, ..Self::default() };
        let mut remote = BTreeMap::new();
        if let Some(entries) = inventory {
            for entry in entries {
                if remote.insert(entry.hash.as_str(), entry.size_bytes).is_some() {
                    return Err(CloudError::Protocol("duplicate remote hash"));
                }
            }
        }
        let mut unique: BTreeMap<&str, &Master> = BTreeMap::new();
        for m in local {
            m.validate()?;
            let first = unique.entry(&m.hash).or_insert(m);
            if first.size_bytes != m.size_bytes {
                return Err(CloudError::Invalid("inconsistent sizes for one hash"));
            }
            if first.rel_path > m.rel_path {
                *first = m;
            }
        }
        let mut ordered: Vec<_> = unique.into_values().collect();
        ordered.sort_by(|a, b| a.rel_path.cmp(&b.rel_path).then_with(|| a.hash.cmp(&b.hash)));
        for m in ordered {
            let known = confirmed.contains(&m.hash);
            let matches = remote.get(m.hash.as_str()) == Some(&m.size_bytes);
            if known && (inventory.is_none() || matches) {
                plan.verified.push(m.clone());
            } else if matches {
                plan.verify.push(m.clone());
            } else {
                if known {
                    plan.invalidate.push(m.hash.clone());
                }
                plan.bytes_remaining = plan.bytes_remaining.checked_add(m.size_bytes).ok_or(CloudError::Invalid("backup size overflow"))?;
                plan.upload.push(m.clone());
            }
        }
        if inventory.is_some() {
            // A previously released original may no longer be on this disk.
            // Its missing remote copy must also be reported to the library.
            plan.invalidate.extend(confirmed.iter().filter(|h| !remote.contains_key(h.as_str())).cloned());
            plan.invalidate.sort();
            plan.invalidate.dedup();
        }
        if config.low_bandwidth && trigger == Trigger::Automatic {
            plan.pause = Some(Pause::Metered);
        } else if let Some(available_bytes) = available_bytes.filter(|&n| n < plan.bytes_remaining) {
            plan.pause = Some(Pause::Quota { available_bytes });
        }
        Ok(plan)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn master(id: u8, path: &str) -> Master {
        Master { hash: format!("{id:064x}"), rel_path: path.into(), size_bytes: 10 }
    }

    #[test]
    fn stable_order_dedup_and_stale_confirmations() {
        let a = master(1, "a.flac");
        let b = master(2, "b.flac");
        let c = master(3, "c.flac");
        let d = master(4, "d.flac");
        let mut local = vec![d.clone(), c.clone(), b.clone(), a.clone(), master(1, "z.flac")];
        let known = HashSet::from([a.hash.clone(), b.hash.clone(), d.hash.clone()]);
        let remote = [
            CloudEntry { hash: a.hash.clone(), size_bytes: 9 },
            CloudEntry { hash: b.hash.clone(), size_bytes: 10 },
            CloudEntry { hash: c.hash.clone(), size_bytes: 10 },
        ];
        let build =
            |files: &[Master]| BackupPlan::new(files, &known, Some(&remote), Some(20), CloudConfig::default(), Trigger::Automatic).unwrap();
        let plan = build(&local);
        local.reverse();
        assert_eq!(build(&local), plan);
        assert_eq!(plan.bytes_remaining, 20);
        assert_eq!(plan.pause, None);
        assert_eq!(plan.invalidate, [a.hash.clone(), d.hash.clone()]);
        assert_eq!(plan.upload, [a, d]);
        assert_eq!(plan.verified, [b]);
        assert_eq!(plan.verify, [c]);
        let offline = BackupPlan::new(&local, &known, None, None, CloudConfig::default(), Trigger::Manual).unwrap();
        assert_eq!(offline.verified.len(), 3);
        assert!(offline.invalidate.is_empty());
    }

    #[test]
    fn manual_overrides_metering_only() {
        let config = CloudConfig { low_bandwidth: true, upload_kbps: 800 };
        let plan = |trigger, quota| BackupPlan::new(&[master(1, "song.flac")], &HashSet::new(), None, quota, config, trigger).unwrap();
        assert_eq!(plan(Trigger::Automatic, None).pause, Some(Pause::Metered));
        assert_eq!(plan(Trigger::Automatic, None).ready_uploads().count(), 0);
        assert_eq!(plan(Trigger::Manual, None).ready_uploads().count(), 1);
        assert_eq!(plan(Trigger::Manual, Some(9)).pause, Some(Pause::Quota { available_bytes: 9 }));
        assert_eq!(plan(Trigger::Manual, None).pause, None);
        assert_eq!(plan(Trigger::Manual, None).config.bytes_per_second(), 100_000);
    }

    #[test]
    fn missing_remote_after_local_release() {
        let hash = master(1, "song.flac").hash;
        let known = HashSet::from([hash.clone()]);
        let plan = BackupPlan::new(&[], &known, Some(&[]), None, CloudConfig::default(), Trigger::Automatic).unwrap();
        assert_eq!(plan.invalidate, [hash]);
    }

    #[test]
    fn rejects_traversal_and_conflicting_sizes() {
        let plan = |files: &[Master]| BackupPlan::new(files, &HashSet::new(), None, None, CloudConfig::default(), Trigger::Manual);
        for path in ["../x", "C:/song", "a\\..\\song", "/x"] {
            assert!(plan(&[master(1, path)]).is_err());
        }
        let m = master(1, "one");
        assert!(plan(&[m.clone(), Master { size_bytes: 12, ..m }]).is_err());
    }
}
