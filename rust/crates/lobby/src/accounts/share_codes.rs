use super::*;

impl Accounts {
    /// Issue a unique same-server custom share code bound to `creator`, retrying
    /// candidates on collision without overwriting another creator's entry.
    pub fn issue_custom_share_code(
        &self,
        creator: &Account,
        candidates: &[String],
        config_version: u32,
        kind: LocalCustomCodeKind,
        payload: String,
    ) -> io::Result<Option<LocalCustomCodeRecord>> {
        let mut taken = std::collections::BTreeMap::new();
        for path in fs::read_dir(&self.directory)?.flatten().map(|e| e.path()) {
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Ok((profile, _, _)) = read_profile(&path) {
                for (code, rec) in profile.custom_share_codes {
                    taken.insert(code, rec.creator_account_lo);
                }
            }
        }
        let chosen = candidates.iter().find_map(|raw| {
            let code = raw.trim().to_ascii_uppercase();
            (!code.is_empty() && !taken.contains_key(&code)).then_some(code)
        });
        let Some(code) = chosen else {
            return Ok(None);
        };
        let record = LocalCustomCodeRecord {
            code: code.clone(),
            creator_account_lo: creator.account_lo,
            config_version,
            kind,
            payload,
            revoked: false,
        };
        creator.edit_profile(|profile| {
            profile.custom_share_codes.insert(code, record.clone());
            Ok(Some(record))
        })
    }

    /// Resolve a same-server share code across persisted profiles; rejects
    /// revoked codes and type mismatches without mutating any profile.
    pub fn resolve_custom_share_code(
        &self,
        code: &str,
        expected_kind: LocalCustomCodeKind,
    ) -> io::Result<Option<LocalCustomCodeRecord>> {
        let code = code.trim().to_ascii_uppercase();
        for path in fs::read_dir(&self.directory)?.flatten().map(|e| e.path()) {
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Ok((profile, _, _)) = read_profile(&path) {
                if let Some(rec) = profile.custom_share_codes.get(&code) {
                    if rec.revoked {
                        return Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "share code revoked",
                        ));
                    }
                    if rec.kind != expected_kind {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "share code type mismatch",
                        ));
                    }
                    return Ok(Some(rec.clone()));
                }
            }
        }
        Ok(None)
    }

    pub fn revoke_custom_share_code(&self, creator: &Account, code: &str) -> io::Result<bool> {
        let code = code.trim().to_ascii_uppercase();
        let updated = creator.edit_profile(|profile| {
            let Some(rec) = profile.custom_share_codes.get_mut(&code) else {
                return Ok(None);
            };
            if rec.creator_account_lo != creator.account_lo {
                return Ok(None);
            }
            rec.revoked = true;
            Ok(Some(true))
        })?;
        Ok(updated.unwrap_or(false))
    }
}
