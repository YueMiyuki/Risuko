use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString};

const APP_ICON: &str = "app-icon.svg";
const APP_ICON_SVG: &[u8] = include_bytes!("../../icons/icon.svg");
const LOGO: &str = "logo.svg";
const LOGO_SVG: &[u8] = include_bytes!("../../../static/logo.svg");

gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [
        Activity,
        Archive,
        ArrowDownNarrowWide,
        ArrowUpNarrowWide,
        CalendarClock,
        ChartColumn,
        ChevronsDownUp,
        CircleDashed,
        Clock,
        CloudUpload,
        Dices,
        Download,
        Eraser,
        FilePlus,
        Film,
        FolderDown,
        FolderTree,
        Gauge,
        Github,
        GripVertical,
        Headphones,
        Image,
        LayoutList,
        LifeBuoy,
        Link,
        ListChecks,
        LogIn,
        Magnet,
        Maximize2,
        Minimize2,
        Music,
        Package,
        Pencil,
        Plug,
        Power,
        Radio,
        RotateCcw,
        Scale,
        SearchX,
        Share2,
        ShieldCheck,
        ShieldOff,
        SlidersHorizontal,
        Tag,
        Trash,
        Users,
        Wrench,
        X,
    ]
);

pub struct RisukoAssets;

impl AssetSource for RisukoAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == APP_ICON {
            return Ok(Some(Cow::Borrowed(APP_ICON_SVG)));
        }
        if path == LOGO {
            return Ok(Some(Cow::Borrowed(LOGO_SVG)));
        }
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut items = gpui_kit::assets::Assets.list(path)?;
        for asset in [APP_ICON, LOGO] {
            if asset.starts_with(path) {
                items.push(asset.into());
            }
        }
        for extra in ExtraIcons.list(path)? {
            if !items.contains(&extra) {
                items.push(extra);
            }
        }
        Ok(items)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use gpui_kit::AssetSource as _;

    use super::RisukoAssets;

    fn used_icons(dir: &Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).expect("list sources") {
            let path = entry.expect("source").path();
            if path.is_dir() {
                used_icons(&path, found);
                continue;
            }
            let source = std::fs::read_to_string(&path).expect("read source");
            let names = source.split("IconName::").skip(1).map(|rest| {
                let end = rest.find(|c: char| !c.is_ascii_alphanumeric());
                rest[..end.unwrap_or(rest.len())].to_string()
            });
            found.extend(names.filter(|name| name.starts_with(char::is_uppercase)));
        }
    }

    // Icons outside the bundle draw nothing and give no error
    #[test]
    fn every_icon_in_the_sources_is_bundled() {
        let mut used = Vec::new();
        used_icons(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut used,
        );
        assert!(used.len() > 50);
        let bundled = RisukoAssets.list("icons/").expect("list icons");
        let bundled: Vec<String> = bundled.iter().map(|path| path.replace('-', "")).collect();
        used.retain(|name| !bundled.contains(&format!("icons/{}.svg", name.to_lowercase())));
        assert_eq!(used, Vec::<String>::new());
    }
}
