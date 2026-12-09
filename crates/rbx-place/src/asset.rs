//! Content URI parsing and safe resolution against preserved Roblox data folders.
//!
//! Only local `rbxasset://` / folder-relative lookups are resolved on disk.
//! `rbxassetid://`, `rbxgameasset://`, `rbxthumb://`, `http(s)://`, `rbxcdn://`,
//! and object references are reported honestly as remote/service-bound rather than
//! silently fabricated.

use std::collections::BTreeMap;

use rbx_ipa::SafeRelPath;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "scheme")]
pub enum ContentUri {
    Empty,
    /// `rbxasset://<relative path inside Roblox content roots>`
    LocalRbxAsset {
        path: String,
    },
    /// `rbxlocal://<relative path>` (legacy alias treated like local content)
    LocalAlias {
        path: String,
    },
    /// `rbxgameasset://Category/Name` — depends on DataModel AssetFolder mappings.
    GameAsset {
        category: String,
        name: String,
    },
    /// `rbxassetid://<numeric or string id>`
    RemoteAssetId {
        id: String,
    },
    /// `rbxthumb://type=...&w=...&h=...&id=...`
    Thumbnail {
        query: String,
    },
    /// `http://` / `https://` / `rbxhttp://`
    Http {
        url: String,
    },
    /// Modern `Content` object reference or other Roblox internal scheme.
    Other {
        raw: String,
    },
}

impl ContentUri {
    pub fn parse(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Self::Empty;
        }
        if let Some(rest) = trimmed.strip_prefix("rbxasset://") {
            return Self::LocalRbxAsset {
                path: rest.trim_start_matches('/').to_owned(),
            };
        }
        if let Some(rest) = trimmed.strip_prefix("rbxlocal://") {
            return Self::LocalAlias {
                path: rest.trim_start_matches('/').to_owned(),
            };
        }
        if let Some(rest) = trimmed.strip_prefix("rbxgameasset://") {
            let (cat, name) = rest.split_once('/').unwrap_or(("Images", rest));
            return Self::GameAsset {
                category: cat.to_owned(),
                name: name.to_owned(),
            };
        }
        if let Some(rest) = trimmed.strip_prefix("rbxassetid://") {
            return Self::RemoteAssetId {
                id: rest.to_owned(),
            };
        }
        if let Some(rest) = trimmed.strip_prefix("rbxthumb://") {
            return Self::Thumbnail {
                query: rest.to_owned(),
            };
        }
        if trimmed.starts_with("http://")
            || trimmed.starts_with("https://")
            || trimmed.starts_with("rbxhttp://")
            || trimmed.starts_with("https")
        {
            return Self::Http {
                url: trimmed.to_owned(),
            };
        }
        Self::Other {
            raw: trimmed.chars().take(256).collect(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolutionStatus {
    Found,
    MissingLocal,
    RejectedUnsafeLocalPath,
    RequiresGameAssetMap,
    RequiresNetwork,
    RequiresThumbnailService,
    NotLocallyResolvable,
    Empty,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedContent {
    pub uri: ContentUri,
    pub status: ResolutionStatus,
    pub matched_relative_path: Option<String>,
    pub tried_candidates: Vec<String>,
}

/// Case-sensitive index over preserved Roblox data files.
/// Keys are paths relative to `RobloxLib.framework/` (e.g. `content/textures/...`,
/// `ExtraContent/textures/...`, `ios/textures/...`) plus direct entries.
#[derive(Debug, Clone, Default)]
pub struct ContentIndex {
    exact: BTreeMap<String, String>,
    by_filename: BTreeMap<String, Vec<String>>,
}

impl ContentIndex {
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert a path relative to `RobloxLib.framework/` (or already `Payload/...`).
    pub fn insert(&mut self, rel: &SafeRelPath) {
        let key = rel.as_str().to_owned();
        if let Some(name) = key.rsplit('/').next() {
            if !name.is_empty() {
                self.by_filename
                    .entry(name.to_owned())
                    .or_default()
                    .push(key.clone());
            }
        }
        self.exact.insert(key.clone(), key);
    }

    pub fn len(&self) -> usize {
        self.exact.len()
    }

    pub fn is_empty(&self) -> bool {
        self.exact.is_empty()
    }

    pub fn get_exact(&self, rel: &str) -> Option<&str> {
        self.exact.get(rel).map(String::as_str)
    }

    pub fn resolve(&self, raw: &str) -> ResolvedContent {
        let uri = ContentUri::parse(raw);
        match &uri {
            ContentUri::Empty => ResolvedContent {
                uri,
                status: ResolutionStatus::Empty,
                matched_relative_path: None,
                tried_candidates: Vec::new(),
            },
            ContentUri::LocalRbxAsset { path } | ContentUri::LocalAlias { path } => {
                self.resolve_local(&uri, path)
            }
            ContentUri::GameAsset { .. } => ResolvedContent {
                uri,
                status: ResolutionStatus::RequiresGameAssetMap,
                matched_relative_path: None,
                tried_candidates: Vec::new(),
            },
            ContentUri::RemoteAssetId { .. } | ContentUri::Http { .. } => ResolvedContent {
                uri,
                status: ResolutionStatus::RequiresNetwork,
                matched_relative_path: None,
                tried_candidates: Vec::new(),
            },
            ContentUri::Thumbnail { .. } => ResolvedContent {
                uri,
                status: ResolutionStatus::RequiresThumbnailService,
                matched_relative_path: None,
                tried_candidates: Vec::new(),
            },
            ContentUri::Other { .. } => ResolvedContent {
                uri,
                status: ResolutionStatus::NotLocallyResolvable,
                matched_relative_path: None,
                tried_candidates: Vec::new(),
            },
        }
    }

    fn resolve_local(&self, uri: &ContentUri, path: &str) -> ResolvedContent {
        let safe = match SafeRelPath::parse(path) {
            Ok(s) => s,
            Err(_) => {
                return ResolvedContent {
                    uri: uri.clone(),
                    status: ResolutionStatus::RejectedUnsafeLocalPath,
                    matched_relative_path: None,
                    tried_candidates: Vec::new(),
                };
            }
        };
        let p = safe.as_str();
        // Strip common Roblox prefixes seen in rbxasset:// URIs.
        let stripped = p
            .strip_prefix("RobloxLib.framework/")
            .or_else(|| p.strip_prefix("Content/"))
            .map(|rest| {
                if p.starts_with("Content/") && !p.starts_with("content/") {
                    format!("content/{rest}")
                } else {
                    rest.to_owned()
                }
            })
            .unwrap_or_else(|| p.to_owned());

        let mut candidates = vec![
            stripped.clone(),
            format!("content/{stripped}"),
            format!("ExtraContent/{stripped}"),
            format!("ios/{stripped}"),
        ];
        candidates.dedup();
        for c in &candidates {
            if let Some(hit) = self.exact.get(c) {
                return ResolvedContent {
                    uri: uri.clone(),
                    status: ResolutionStatus::Found,
                    matched_relative_path: Some(hit.clone()),
                    tried_candidates: candidates,
                };
            }
        }
        if let Some(name) = stripped.rsplit('/').next() {
            if let Some(hits) = self.by_filename.get(name) {
                if hits.len() == 1 {
                    return ResolvedContent {
                        uri: uri.clone(),
                        status: ResolutionStatus::Found,
                        matched_relative_path: Some(hits[0].clone()),
                        tried_candidates: candidates,
                    };
                }
            }
        }
        ResolvedContent {
            uri: uri.clone(),
            status: ResolutionStatus::MissingLocal,
            matched_relative_path: None,
            tried_candidates: candidates,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_preserved_content_without_traversal() {
        let mut idx = ContentIndex::new();
        for p in [
            "content/textures/arrow.png",
            "ExtraContent/models/Ring.rbxm",
            "ios/textures/water/normal_24.ktx",
        ] {
            idx.insert(&SafeRelPath::parse(p).unwrap());
        }
        assert_eq!(idx.len(), 3);

        let r1 = idx.resolve("rbxasset://textures/arrow.png");
        assert_eq!(r1.status, ResolutionStatus::Found);
        assert_eq!(
            r1.matched_relative_path.as_deref(),
            Some("content/textures/arrow.png")
        );

        let r2 = idx.resolve("rbxasset://ExtraContent/models/Ring.rbxm");
        assert_eq!(r2.status, ResolutionStatus::Found);

        let r3 = idx.resolve("rbxasset://water/normal_24.ktx");
        assert_eq!(r3.status, ResolutionStatus::Found);

        let bad = idx.resolve("rbxasset://../../../etc/passwd");
        assert_eq!(bad.status, ResolutionStatus::RejectedUnsafeLocalPath);

        let remote = idx.resolve("rbxassetid://123456");
        assert_eq!(remote.status, ResolutionStatus::RequiresNetwork);

        let miss = idx.resolve("rbxasset://textures/does_not_exist.png");
        assert_eq!(miss.status, ResolutionStatus::MissingLocal);
        assert!(!miss.tried_candidates.is_empty());
    }
}
