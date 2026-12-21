//! The version label a build shows (#245). `build.rs` includes this file (`#[path]`) to turn
//! the release tag into `PRODUCT_LABEL`, so it uses only `std`; the library compiles it only
//! for its tests. The tag rule is the version gate's too (`scripts/release-tag.mjs`): both are
//! pinned by `scripts/release-tags.json`, and `scripts/check-release-label.mjs` checks what
//! `build.rs` makes of each kind of tag.

/// The label of a release build of `version`, from its tag: the tag without its `v`
/// (`v0.5.0` → `0.5.0`, `v0.5.1-rc.1` → `0.5.1-rc.1`). The tag must be `v<version>` with an
/// optional `-alpha.N`, `-beta.N` or `-rc.N`.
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

/// The label of every other build (development, CI, dry runs): a development build of the code
/// whose `product.json` says `version`, usually the last release (or, after `release:prep`,
/// the one being prepared). SemVer build metadata, so it ranks as equal to `version`; a
/// pre-release suffix (`-dev`) would rank *below* it.
pub fn unreleased_label(version: &str) -> String {
    format!("{version}+dev")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `scripts/release-tags.json`, which also pins the version gate's rule.
    fn tags() -> serde_json::Value {
        serde_json::from_str(include_str!("../../../../scripts/release-tags.json")).unwrap()
    }

    #[test]
    fn a_release_tag_of_the_version_is_its_label() {
        let tags = tags();
        let version = tags["version"].as_str().unwrap();
        let accepted = tags["accepted"].as_object().unwrap();
        assert!(!accepted.is_empty());
        for (tag, label) in accepted {
            assert_eq!(
                release_label(version, tag).as_deref(),
                Ok(label.as_str().unwrap()),
                "{tag:?}"
            );
        }
    }

    #[test]
    fn other_tags_are_refused() {
        let tags = tags();
        let version = tags["version"].as_str().unwrap();
        let rejected = tags["rejected"].as_array().unwrap();
        assert!(!rejected.is_empty());
        for tag in rejected {
            let tag = tag.as_str().unwrap();
            assert!(release_label(version, tag).is_err(), "{tag:?}");
        }
    }

    #[test]
    fn an_unreleased_build_is_a_dev_build_of_the_version() {
        assert_eq!(unreleased_label("0.5.0"), "0.5.0+dev");
    }
}
