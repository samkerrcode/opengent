use serde::Serialize;
use ts_rs::TS;

/// Product identity, sourced from the repository-level `product.json` at build time.
///
/// `display_name` is presentation-only and may change. `slug`, `data_dir_name` and
/// `identifier` are stable technical identities used for paths, keychain namespaces and
/// bundle IDs; changing them requires an explicit migration.
#[derive(Debug, Clone, Copy, Serialize, TS)]
#[ts(export)]
pub struct ProductInfo {
    pub display_name: &'static str,
    pub slug: &'static str,
    pub data_dir_name: &'static str,
    pub identifier: &'static str,
    /// `X.Y.Z` from `product.json`: the release being built, or between releases the last one.
    /// What the bundle, the HTTP `User-Agent` and MCP `clientInfo` carry. Show `label` instead.
    pub version: &'static str,
    /// The version as the app shows it. A release build (`release.yml` on a tag push) shows its
    /// tag without the `v` (`0.5.0`, `0.5.1-rc.1`); every other build shows `<version>+dev`, a
    /// development build of `version`'s code. Display only.
    pub label: &'static str,
    /// Whether this is a release build, made from a release tag. Display only: it is set by
    /// whoever builds the binary, so it never proves a build is official and must never
    /// change what the app allows or does.
    pub released: bool,
    pub description: &'static str,
    /// The committer address of commits made by commands (`native::git`), with
    /// `display_name` as the name. Never a real person's address.
    pub git_email: &'static str,
}

const PRODUCT: ProductInfo = ProductInfo {
    display_name: env!("PRODUCT_DISPLAY_NAME"),
    slug: env!("PRODUCT_SLUG"),
    data_dir_name: env!("PRODUCT_DATA_DIR_NAME"),
    identifier: env!("PRODUCT_IDENTIFIER"),
    version: env!("PRODUCT_VERSION"),
    label: env!("PRODUCT_LABEL"),
    released: !env!("PRODUCT_RELEASED").is_empty(),
    description: env!("PRODUCT_DESCRIPTION"),
    git_email: env!("PRODUCT_GIT_EMAIL"),
};

pub const fn product() -> &'static ProductInfo {
    &PRODUCT
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_fields_are_populated() {
        let p = product();
        assert!(!p.display_name.is_empty());
        assert!(p.data_dir_name.starts_with('.'));
        assert!(p.identifier.contains('.'));
        assert_eq!(p.version.split('.').count(), 3);
        assert!(p.git_email.contains('@'));
    }

    #[test]
    fn the_label_is_the_version_or_a_dev_build_of_it() {
        let p = product();
        if p.released {
            let rest = p
                .label
                .strip_prefix(p.version)
                .expect("a release label starts with it");
            assert!(rest.is_empty() || rest.starts_with('-'), "{}", p.label);
        } else {
            assert_eq!(p.label, format!("{}+dev", p.version));
        }
    }
}
