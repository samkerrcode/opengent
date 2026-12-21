//! The version label a build shows (#245). `build.rs` includes this file (`#[path]`) to turn
//! the release tag into `PRODUCT_LABEL`, so it uses only `std`; the library compiles it only
//! for its tests.

/// The label of a release build of `version`, from its tag: the tag without its `v`
/// (`v0.5.0` → `0.5.0`, `v0.5.1-rc.1` → `0.5.1-rc.1`). The tag must be `v<version>` with an
/// optional `-alpha.N`, `-beta.N` or `-rc.N`: the rule of `scripts/check-release-version.mjs`.
pub fn release_label(version: &str, tag: &str) -> Result<String, String> {
    let fail = |why: &str| Err(format!("release tag {tag:?} {why}"));
    let Some(label) = tag.strip_prefix('v') else {
        return fail("does not start with `v`");
    };
    let (number, pre) = match label.split_once('-') {
        Some((number, pre)) => (number, Some(pre)),
        None => (label, None),
    };
    let numeric = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if number.split('.').count() != 3 || !number.split('.').all(numeric) {
        return fail("is not vX.Y.Z or vX.Y.Z-(alpha|beta|rc).N");
    }
    if let Some(pre) = pre {
        let valid = pre
            .split_once('.')
            .is_some_and(|(kind, n)| matches!(kind, "alpha" | "beta" | "rc") && numeric(n));
        if !valid {
            return fail("is not vX.Y.Z or vX.Y.Z-(alpha|beta|rc).N");
        }
    }
    if number != version {
        return fail(&format!("does not match product.json version {version:?}"));
    }
    Ok(label.to_owned())
}

/// The label of every other build (development, CI, dry runs): SemVer build metadata, read as
/// "built after `version`". A pre-release suffix (`-dev`) would sort *before* `version`.
pub fn unreleased_label(version: &str) -> String {
    format!("{version}+dev")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_release_tag_of_the_version_is_its_label() {
        for (tag, label) in [
            ("v0.5.0", "0.5.0"),
            ("v0.5.0-alpha.1", "0.5.0-alpha.1"),
            ("v0.5.0-beta.2", "0.5.0-beta.2"),
            ("v0.5.0-rc.10", "0.5.0-rc.10"),
        ] {
            assert_eq!(release_label("0.5.0", tag).as_deref(), Ok(label));
        }
    }

    #[test]
    fn other_tags_are_refused() {
        for tag in [
            "",
            "0.5.0",
            "v0.5.1",
            "v0.5",
            "v0.5.0.1",
            "v0.5.x",
            "v0.5.0-",
            "v0.5.0-rc",
            "v0.5.0-rc.",
            "v0.5.0-rc.1a",
            "v0.5.0-dev.1",
            "v0.5.0-rc.1-rc.2",
            "v0.5.0+dev",
            "V0.5.0",
            "refs/tags/v0.5.0",
        ] {
            assert!(release_label("0.5.0", tag).is_err(), "{tag:?}");
        }
    }

    #[test]
    fn an_unreleased_build_is_after_the_version() {
        assert_eq!(unreleased_label("0.5.0"), "0.5.0+dev");
    }
}
