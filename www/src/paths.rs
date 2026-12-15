/// The URL of one of the page's own files, given as a root path (`/assets/x.js`),
/// or of a file elsewhere, given in full.
///
/// A packaged release keeps the page's files in a folder of their own, named by a
/// content hash (`/releases/<id>/`), and names it in the page:
/// `<meta name="systemless-asset-base" content="/releases/<id>/">`. A root path is
/// then looked up in that folder, so a page only ever loads files of its own
/// release, whatever an older or newer release left in the browser's cache. A page
/// without the tag (the public site, a development build) serves them from `/`.
pub fn asset_path(path: &str) -> String {
    rebase(path.trim(), page_asset_base().as_deref())
}

fn rebase(path: &str, base: Option<&str>) -> String {
    match (base, path.strip_prefix('/')) {
        (Some(base), Some(rest)) if !rest.starts_with('/') => format!("{base}{rest}"),
        _ => path.to_string(),
    }
}

/// A release folder as a root path: `/`, some path, `/`; no host, query or fragment.
fn usable_asset_base(base: &str) -> bool {
    base.len() > 1
        && base.starts_with('/')
        && base.ends_with('/')
        && !base.contains("//")
        && base
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '/' | '-' | '_' | '.'))
        && !base.split('/').any(|part| part == "." || part == "..")
}

#[cfg(target_arch = "wasm32")]
fn page_asset_base() -> Option<String> {
    thread_local! {
        // Read once: the tag is in the page's head before the module runs.
        static BASE: Option<String> = web_sys::window()
            .and_then(|window| window.document())
            .and_then(|document| {
                document
                    .query_selector("meta[name='systemless-asset-base']")
                    .ok()
                    .flatten()
            })
            .and_then(|meta| meta.get_attribute("content"))
            .filter(|base| usable_asset_base(base));
    }
    BASE.with(Clone::clone)
}

#[cfg(not(target_arch = "wasm32"))]
fn page_asset_base() -> Option<String> {
    None
}

pub fn optional_asset_path(path: &str) -> Option<String> {
    let path = asset_path(path);
    (!path.is_empty()).then_some(path)
}

pub fn browser_path_for_route(route: &str, location_path: &str) -> String {
    let _ = location_path;
    slash_terminated_route(route)
}

pub fn normalized_path(path: &str) -> String {
    let trimmed = path.trim();
    let with_slash = if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{trimmed}")
    };
    let mut normalized = with_slash.trim_end_matches('/').to_string();
    if normalized.is_empty() {
        normalized.push('/');
    }
    normalized
}

fn slash_terminated_route(route: &str) -> String {
    let normalized = normalized_path(route);
    if normalized == "/" {
        normalized
    } else {
        format!("{normalized}/")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_routes_are_root_relative() {
        assert_eq!(browser_path_for_route("/example", "/"), "/example/");
        assert_eq!(
            browser_path_for_route("/another-title", "/"),
            "/another-title/"
        );
        assert_eq!(browser_path_for_route("/", "/example"), "/");
    }

    #[test]
    fn assets_can_be_root_relative() {
        assert_eq!(
            asset_path("/assets/audio-worklet.js"),
            "/assets/audio-worklet.js"
        );
    }

    #[test]
    fn assets_can_be_absolute_urls() {
        assert_eq!(
            asset_path("https://assets.example.org/archive.sit"),
            "https://assets.example.org/archive.sit"
        );
    }

    #[test]
    fn missing_optional_assets_do_not_resolve_to_the_current_page() {
        assert_eq!(optional_asset_path(""), None);
        assert_eq!(optional_asset_path("   "), None);
        assert_eq!(
            optional_asset_path(" https://assets.example.org/screenshot.png "),
            Some("https://assets.example.org/screenshot.png".to_string())
        );
    }

    #[test]
    fn a_release_folder_holds_every_root_path_of_its_page() {
        let base = Some("/releases/0123456789abcdef/");
        assert_eq!(
            rebase("/assets/audio-worklet.js", base),
            "/releases/0123456789abcdef/assets/audio-worklet.js"
        );
        assert_eq!(
            rebase("/private/clockwerx.img", base),
            "/releases/0123456789abcdef/private/clockwerx.img"
        );
        assert_eq!(
            rebase("/emulator-worker.js", base),
            "/releases/0123456789abcdef/emulator-worker.js"
        );
    }

    #[test]
    fn a_release_folder_leaves_other_urls_alone() {
        let base = Some("/releases/0123456789abcdef/");
        for url in [
            "https://assets.example.org/archive.sit",
            "//assets.example.org/archive.sit",
            "relative/file.js",
            "",
        ] {
            assert_eq!(rebase(url, base), url);
        }
        assert_eq!(rebase("/assets/x.js", None), "/assets/x.js");
    }

    #[test]
    fn only_a_plain_root_folder_is_a_release_folder() {
        assert!(usable_asset_base("/releases/0123456789abcdef/"));
        for base in [
            "",
            "/",
            "releases/a/",
            "/releases/a",
            "//cdn.example/a/",
            "https://example.org/a/",
            "/releases/../a/",
            "/releases/a/?x=1/",
            "/releases/a b/",
        ] {
            assert!(!usable_asset_base(base), "{base:?}");
        }
    }
}
