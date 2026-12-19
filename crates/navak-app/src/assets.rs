//! The images the window and the gallery load: the component library's
//! default icons plus the few extra ones Navak draws.
//!
//! The library embeds only its default icon set; every extra icon is listed
//! here by name, so the executable carries exactly what the screens use.

use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString};

gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [
        Pin,
        GitBranch,
        SquarePen,
        SquareCheck,
        CornerDownRight,
        SquareDashedMousePointer,
        ListFilter,
        FolderPlus,
        CircleDashed,
        Clock,
        Paperclip,
        GitPullRequest,
        Keyboard,
        Command,
        CircleDot,
        Hourglass,
        Send,
        Power,
        ShieldCheck,
        Wrench,
        Files,
        FileDiff,
        FileCode,
        CloudUpload,
        Image,
        Download,
        Trash,
        Workflow,
        Layers,
        Activity,
        Import,
        MoveHorizontal,
        Smartphone,
        Tablet,
    ]
);

/// The library's icons and Navak's extra ones, for
/// `Application::with_assets`.
#[derive(Clone, Copy, Debug, Default)]
pub struct NavakAssets;

/// Lucide draws its icons with a 2 px stroke on a 24 px grid; at Navak's 12
/// to 16 px that reads heavier than the regular text beside it. A lighter
/// stroke matches the interface text's 400 weight; the shapes stay Lucide's.
const STROKE_FROM: &[u8] = br#"stroke-width="2""#;
const STROKE_TO: &[u8] = br#"stroke-width="1.75""#;

/// `bytes` with Lucide's stroke width replaced; untouched when it has none.
fn lighter(bytes: Cow<'static, [u8]>) -> Cow<'static, [u8]> {
    let Some(at) = bytes
        .windows(STROKE_FROM.len())
        .position(|window| window == STROKE_FROM)
    else {
        return bytes;
    };
    let mut out = Vec::with_capacity(bytes.len() + 3);
    out.extend_from_slice(&bytes[..at]);
    out.extend_from_slice(STROKE_TO);
    out.extend_from_slice(&bytes[at + STROKE_FROM.len()..]);
    Cow::Owned(out)
}

impl AssetSource for NavakAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let bytes = match ExtraIcons.load(path)? {
            Some(bytes) => Some(bytes),
            None => gpui_kit::assets::Assets.load(path)?,
        };
        Ok(bytes.map(|bytes| {
            if path.ends_with(".svg") {
                lighter(bytes)
            } else {
                bytes
            }
        }))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = gpui_kit::assets::Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::assets::IconNamed as _;

    use super::*;

    #[test]
    fn icons_get_the_lighter_stroke() {
        let pin = gpui_kit::assets::IconName::Pin.path();
        let Ok(Some(bytes)) = NavakAssets.load(&pin) else {
            panic!("{pin} does not load");
        };
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains(r#"stroke-width="1.75""#), "{text}");
    }

    #[test]
    fn the_pin_and_the_library_icons_both_load() {
        let pin = gpui_kit::assets::IconName::Pin.path();
        assert!(matches!(NavakAssets.load(&pin), Ok(Some(_))), "{pin}");
        let folder = gpui_kit::component::IconName::Folder.path();
        assert!(matches!(NavakAssets.load(&folder), Ok(Some(_))), "{folder}");
        // The magnifier of the session search field.
        let search = gpui_kit::component::IconName::Search.path();
        assert!(matches!(NavakAssets.load(&search), Ok(Some(_))), "{search}");
    }

    #[test]
    fn the_icons_of_the_new_screens_load() {
        use gpui_kit::assets::IconName as I;
        for name in [
            I::Mic,
            I::Square,
            I::SquarePen,
            I::SquareCheck,
            I::CornerDownRight,
            I::Close,
            I::SquareDashedMousePointer,
            I::ListFilter,
            I::FolderPlus,
            I::CircleDashed,
            I::Clock,
            I::Paperclip,
            I::GitPullRequest,
            I::Keyboard,
            I::Command,
            I::CircleDot,
            I::Hourglass,
            I::Send,
            I::Wrench,
            I::Files,
            I::FileDiff,
            I::FileCode,
            I::CloudUpload,
            I::Image,
            I::Download,
            I::Trash,
            I::Workflow,
            I::Layers,
            I::Activity,
            I::MoveHorizontal,
            I::Smartphone,
            I::Tablet,
        ] {
            let path = name.path();
            assert!(matches!(NavakAssets.load(&path), Ok(Some(_))), "{path}");
        }
    }
}
