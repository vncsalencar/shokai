//! gpui-kit embeds only its components' icons by default. This adds the
//! Lucide icons the app itself uses.

use std::borrow::Cow;

use gpui_kit::assets::icon_assets;
use gpui_kit::*;

icon_assets!(
    ExtraIcons,
    [
        ArrowUpRight,
        Ban,
        Braces,
        ChevronDown,
        ChevronRight,
        CircleAlert,
        Clock,
        Command,
        Database,
        Download,
        Eye,
        FileCode,
        FileText,
        Folder,
        FolderOpen,
        Funnel,
        GitCompare,
        Globe,
        KeyRound,
        Layers,
        Link,
        ListOrdered,
        Lock,
        Maximize2,
        Minimize2,
        NotebookPen,
        PanelLeft,
        PanelRight,
        Play,
        Plus,
        RefreshCw,
        RotateCcw,
        Save,
        Settings,
        ShieldAlert,
        Square,
        SquareFunction,
        SquareTerminal,
        Table2,
        TextWrap,
        Trash,
        Unplug,
        Upload,
        Workflow,
        X,
        Zap
    ]
);

pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = gpui_kit::assets::Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

/// The icon for a kind of relation, in the sidebar, tabs and palette.
pub fn relation_icon(kind: crate::db::RelationKind) -> gpui_kit::assets::IconName {
    use crate::db::RelationKind;
    use gpui_kit::assets::IconName;
    match kind {
        RelationKind::Table => IconName::Table2,
        RelationKind::View => IconName::Eye,
        RelationKind::MaterializedView => IconName::Layers,
        RelationKind::ForeignTable => IconName::Globe,
        RelationKind::Sequence => IconName::ListOrdered,
        RelationKind::Function => IconName::SquareFunction,
        RelationKind::Procedure => IconName::Workflow,
        RelationKind::Trigger => IconName::Zap,
    }
}
