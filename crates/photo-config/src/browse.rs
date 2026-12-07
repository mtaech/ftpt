//! 有界的目录浏览位置：保存文件路径身份，不保存容易漂移的列表下标。
use serde::{Deserialize, Serialize};
use std::path::{Component, Path};

pub const MAX_BROWSE_POSITIONS: usize = 20;

#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum BrowseView {
    #[default]
    Grid,
    Preview,
}

#[cfg_attr(feature = "specta", derive(specta::Type))]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[non_exhaustive]
pub struct BrowsePosition {
    pub directory: String,
    pub relative_path: String,
    pub recursive: bool,
    pub view: BrowseView,
}

impl BrowsePosition {
    pub fn new(
        directory: String,
        relative_path: String,
        recursive: bool,
        view: BrowseView,
    ) -> Self {
        Self {
            directory,
            relative_path,
            recursive,
            view,
        }
    }
    pub fn is_valid(&self) -> bool {
        !self.directory.trim().is_empty()
            && !self.relative_path.is_empty()
            && Path::new(&self.relative_path)
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
    }
}

pub(crate) fn clamp_positions(positions: Vec<BrowsePosition>) -> Vec<BrowsePosition> {
    let mut seen = std::collections::HashSet::new();
    positions
        .into_iter()
        .filter(|p| p.is_valid() && seen.insert(p.directory.clone()))
        .take(MAX_BROWSE_POSITIONS)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_browse_position_rejects_escape_and_absolute_paths() {
        for path in ["", "../a.jpg", "/a.jpg", "sub/../a.jpg", "./a.jpg"] {
            assert!(
                !BrowsePosition::new("/photos".into(), path.into(), false, BrowseView::Grid)
                    .is_valid()
            );
        }
        assert!(
            BrowsePosition::new(
                "/photos".into(),
                "sub/照片 1.jpg".into(),
                true,
                BrowseView::Preview
            )
            .is_valid()
        );
    }
    #[test]
    fn test_old_config_defaults_and_browse_toml_roundtrip() {
        let old: crate::AppConfig = toml::from_str("thumbnailSize = 220").unwrap();
        assert!(!old.auto_advance_after_mark);
        assert!(old.remember_browse_position);
        assert!(old.browse_positions.is_empty());
        let mut cfg = old;
        cfg.auto_advance_after_mark = true;
        cfg.browse_positions.push(BrowsePosition::new(
            "/photos".into(),
            "sub/a.jpg".into(),
            true,
            BrowseView::Preview,
        ));
        let encoded = toml::to_string(&cfg).unwrap();
        let restored: crate::AppConfig = toml::from_str(&encoded).unwrap();
        assert!(restored.auto_advance_after_mark);
        assert_eq!(restored.browse_positions, cfg.browse_positions);
        cfg.remember_browse_position = false;
        assert!(cfg.clamped().browse_positions.is_empty());
    }

    #[test]
    fn test_browse_positions_are_deduplicated_and_bounded() {
        let mut positions =
            vec![BrowsePosition::new("same".into(), "a.jpg".into(), false, BrowseView::Grid); 3];
        positions.extend((0..30).map(|i| {
            BrowsePosition::new(
                format!("folder-{i}"),
                "b.jpg".into(),
                true,
                BrowseView::Preview,
            )
        }));
        let clamped = clamp_positions(positions);
        assert_eq!(clamped.len(), MAX_BROWSE_POSITIONS);
        assert_eq!(clamped.iter().filter(|p| p.directory == "same").count(), 1);
    }
}
