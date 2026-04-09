use std::{
    borrow::Cow,
    ops::{Deref, DerefMut},
    path::Path,
};

use rustc_hash::FxHashSet;
use schemars::{JsonSchema, r#gen, schema::Schema};
use serde::{Deserialize, Deserializer, Serialize};

use crate::{LintPlugins, OxlintEnv, OxlintGlobals, config::OxlintRules};

use super::external_plugins::{ExternalPluginEntry, external_plugins_schema};

// nominal wrapper required to add JsonSchema impl
#[derive(Debug, Default, Clone, Deserialize, Serialize)]
pub struct OxlintOverrides(Vec<OxlintOverride>);

impl OxlintOverrides {
    pub fn new(overrides: Vec<OxlintOverride>) -> Self {
        Self(overrides)
    }
}

impl Deref for OxlintOverrides {
    type Target = Vec<OxlintOverride>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for OxlintOverrides {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl IntoIterator for OxlintOverrides {
    type Item = OxlintOverride;
    type IntoIter = <Vec<OxlintOverride> as IntoIterator>::IntoIter;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

impl<'a> IntoIterator for &'a OxlintOverrides {
    type Item = &'a OxlintOverride;
    type IntoIter = std::slice::Iter<'a, OxlintOverride>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl OxlintOverrides {
    #[inline]
    pub fn empty() -> Self {
        Self(Vec::new())
    }

    // must be explicitly defined to make serde happy
    /// Returns `true` if the overrides list has no elements.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl JsonSchema for OxlintOverrides {
    fn schema_name() -> String {
        "OxlintOverrides".to_owned()
    }

    fn schema_id() -> Cow<'static, str> {
        Cow::Borrowed("OxlintOverrides")
    }

    fn json_schema(r#gen: &mut r#gen::SchemaGenerator) -> Schema {
        r#gen.subschema_for::<Vec<OxlintOverride>>()
    }
}

#[derive(Debug, Default, Clone, Deserialize, Serialize, JsonSchema)]
#[non_exhaustive]
#[serde(deny_unknown_fields)]
pub struct OxlintOverride {
    /// A list of glob patterns to override.
    ///
    /// ## Example
    /// `[ "*.test.ts", "*.spec.ts" ]`
    pub files: GlobSet,

    /// Environments enable and disable collections of global variables.
    pub env: Option<OxlintEnv>,

    /// Enabled or disabled specific global variables.
    pub globals: Option<OxlintGlobals>,

    /// Optionally change what plugins are enabled for this override. When
    /// omitted, the base config's plugins are used.
    #[serde(default)]
    pub plugins: Option<LintPlugins>,

    /// JS plugins for this override, allows usage of ESLint plugins with Oxlint.
    ///
    /// Read more about JS plugins in
    /// [the docs](https://oxc.rs/docs/guide/usage/linter/js-plugins.html).
    ///
    /// Note: JS plugins are in alpha and not subject to semver.
    #[serde(rename = "jsPlugins", default, skip_serializing_if = "Option::is_none")]
    #[schemars(schema_with = "external_plugins_schema")]
    pub external_plugins: Option<FxHashSet<ExternalPluginEntry>>,

    #[serde(default)]
    pub rules: OxlintRules,
}

/// A set of glob patterns.
#[derive(Debug, Default, Clone, Serialize, JsonSchema)]
pub struct GlobSet(Vec<String>);

impl<'de> Deserialize<'de> for GlobSet {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self::new(Vec::<String>::deserialize(deserializer)?))
    }
}

impl GlobSet {
    pub fn new<S: AsRef<str>, I: IntoIterator<Item = S>>(patterns: I) -> Self {
        Self(
            patterns
                .into_iter()
                .map(|pat| {
                    let pattern = pat.as_ref();
                    // Normalize patterns starting with "./" to remove the prefix
                    // since paths are matched relative to the config file's directory
                    let (pattern, had_dot_slash) =
                        pattern.strip_prefix("./").map_or((pattern, false), |s| (s, true));

                    if pattern.contains('/') {
                        pattern.to_owned()
                    } else if had_dot_slash {
                        // Pattern started with "./", treat as literal path relative to config
                        pattern.to_owned()
                    } else {
                        // Pattern has no path separator, make it recursive
                        let mut s = String::with_capacity(pattern.len() + 3);
                        s.push_str("**/");
                        s.push_str(pattern);
                        s
                    }
                })
                .collect::<Vec<_>>(),
        )
    }

    pub fn is_match(&self, path: &str) -> bool {
        self.0.iter().any(|glob| fast_glob::glob_match(glob, path))
    }

    /// Rebase glob patterns from one config directory to another.
    ///
    /// When a child config extends a parent, the parent's override `files` patterns
    /// are relative to the parent's directory. After merging, the patterns are matched
    /// against paths relative to the child's directory. This method adjusts the patterns
    /// by prepending the relative path from the child directory to the parent directory.
    ///
    /// For example, if the parent is at the repo root and the child is at
    /// `packages/rpc/cache/`, a parent pattern like `packages/rpc/cache/src/**/*.ts`
    /// is rebased to `src/**/*.ts` (since file paths will be relative to the child dir).
    pub fn rebase(&self, from_dir: &Path, to_dir: &Path) -> Self {
        if from_dir == to_dir {
            return self.clone();
        }

        let patterns = self.0.iter().map(|pattern| {
            // Only rebase patterns that contain path separators (directory-qualified patterns).
            // Recursive patterns like `**/*.ts` work the same regardless of base directory.
            if !pattern.contains('/') {
                return pattern.clone();
            }

            // Try to strip the to_dir prefix from the pattern.
            // e.g. pattern = "packages/rpc/cache/src/**/*.ts", to_dir relative to from_dir = "packages/rpc/cache"
            // Result: "src/**/*.ts"
            if let Ok(relative_to) = to_dir.strip_prefix(from_dir) {
                let prefix = relative_to.to_string_lossy();
                let prefix_with_slash = format!("{prefix}/");
                if let Some(stripped) = pattern.strip_prefix(&prefix_with_slash) {
                    return stripped.to_owned();
                }
            }

            // Try the reverse: prepend the from_dir relative path.
            // e.g. pattern = "src/**/*.ts", from_dir relative to to_dir = "../.."
            // This case handles parent patterns that are relative and need path prefixing.
            if let Ok(relative_from) = from_dir.strip_prefix(to_dir) {
                let prefix = relative_from.to_string_lossy();
                return format!("{prefix}/{pattern}");
            }

            pattern.clone()
        }).collect::<Vec<_>>();

        Self(patterns)
    }
}

#[cfg(test)]
mod test {
    use crate::config::{globals::GlobalValue, plugins::LintPlugins};

    use super::*;
    use serde_json::{from_value, json};

    #[test]
    fn test_globset() {
        let config: OxlintOverride = from_value(json!({
            "files": ["*.tsx",],
        }))
        .unwrap();
        assert!(config.files.is_match("/some/path/foo.tsx"));
        assert!(!config.files.is_match("/some/path/foo.ts"));

        let config: OxlintOverride = from_value(json!({
            "files": ["lib/*.ts",],
        }))
        .unwrap();
        assert!(config.files.is_match("lib/foo.ts"));
        assert!(!config.files.is_match("src/foo.ts"));

        // Test that patterns with "./" prefix are normalized
        // Fixes https://github.com/oxc-project/oxc/issues/18952
        let config: OxlintOverride = from_value(json!({
            "files": ["./index.js",],
        }))
        .unwrap();
        assert!(config.files.is_match("index.js"));
        assert!(!config.files.is_match("src/index.js"));

        let config: OxlintOverride = from_value(json!({
            "files": ["./src/*.ts",],
        }))
        .unwrap();
        assert!(config.files.is_match("src/foo.ts"));
        assert!(!config.files.is_match("lib/foo.ts"));

        // Test "./*.js" pattern - should match only files in current directory
        let config: OxlintOverride = from_value(json!({
            "files": ["./*.js",],
        }))
        .unwrap();
        assert!(config.files.is_match("file.js"));
        assert!(!config.files.is_match("src/file.js"));
        assert!(!config.files.is_match("nested/dir/file.js"));

        // Test "./**/*.js" pattern - should match .js files in all subdirectories
        let config: OxlintOverride = from_value(json!({
            "files": ["./**/*.js",],
        }))
        .unwrap();
        assert!(config.files.is_match("src/file.js"));
        assert!(config.files.is_match("nested/dir/file.js"));
        assert!(config.files.is_match("file.js"));
        assert!(!config.files.is_match("file.ts"));

        // Test that patterns with "../" prefix are kept as-is (not normalized)
        let config: OxlintOverride = from_value(json!({
            "files": ["../foo.js",],
        }))
        .unwrap();
        assert!(config.files.is_match("../foo.js"));
        assert!(!config.files.is_match("foo.js"));
    }

    #[test]
    fn test_parsing_plugins() {
        let config: OxlintOverride = from_value(json!({
            "files": ["*.tsx"],
        }))
        .unwrap();
        assert_eq!(config.plugins, None);

        let config: OxlintOverride = from_value(json!({
            "files": ["*.tsx"],
            "plugins": [],
        }))
        .unwrap();
        assert_eq!(config.plugins, Some(LintPlugins::empty()));

        let config: OxlintOverride = from_value(json!({
            "files": ["*.tsx"],
            "plugins": ["typescript", "react"],
        }))
        .unwrap();
        assert_eq!(config.plugins, Some(LintPlugins::REACT | LintPlugins::TYPESCRIPT));
    }

    #[test]
    fn test_parsing_globals() {
        let config: OxlintOverride = from_value(json!({
            "files": ["*.tsx"],
        }))
        .unwrap();
        assert!(config.globals.is_none());

        let config: OxlintOverride = from_value(json!({
            "files": ["*.tsx"],
            "globals": {
                "Foo": "readable"
            },
        }))
        .unwrap();

        assert_eq!(*config.globals.unwrap().get("Foo").unwrap(), GlobalValue::Readonly);
    }

    #[test]
    fn test_parsing_env() {
        let config: OxlintOverride = from_value(json!({
            "files": ["*.tsx"],
        }))
        .unwrap();
        assert!(config.env.is_none());

        let config: OxlintOverride = from_value(json!({
            "files": ["*.tsx"],
            "env": {
                "es2022": true,
                "es2023": false,
            },
        }))
        .unwrap();

        let env = &config.env.unwrap();
        assert!(env.contains("es2022"));
        assert!(!env.contains("es2023"));
    }

    #[test]
    fn test_globset_rebase_parent_to_child() {
        // Parent config at repo root has pattern "packages/rpc/cache/src/**/*.ts"
        // Child config is at "packages/rpc/cache/"
        // After rebase, pattern should become "src/**/*.ts"
        let glob = GlobSet::new(vec!["packages/rpc/cache/src/**/*.ts"]);
        let from_dir = Path::new("/repo");
        let to_dir = Path::new("/repo/packages/rpc/cache");
        let rebased = glob.rebase(from_dir, to_dir);
        assert!(rebased.is_match("src/foo.ts"));
        assert!(rebased.is_match("src/nested/bar.ts"));
        assert!(!rebased.is_match("other/foo.ts"));
    }

    #[test]
    fn test_globset_rebase_child_to_parent() {
        // Child config has pattern "src/**/*.ts"
        // Parent config is at repo root, child at "packages/rpc/cache/"
        // After rebase, pattern should become "packages/rpc/cache/src/**/*.ts"
        let glob = GlobSet::new(vec!["src/**/*.ts"]);
        let from_dir = Path::new("/repo/packages/rpc/cache");
        let to_dir = Path::new("/repo");
        let rebased = glob.rebase(from_dir, to_dir);
        assert!(rebased.is_match("packages/rpc/cache/src/foo.ts"));
        assert!(!rebased.is_match("src/foo.ts"));
    }

    #[test]
    fn test_globset_rebase_same_dir() {
        let glob = GlobSet::new(vec!["src/**/*.ts"]);
        let dir = Path::new("/repo");
        let rebased = glob.rebase(dir, dir);
        assert!(rebased.is_match("src/foo.ts"));
    }

    #[test]
    fn test_globset_rebase_preserves_recursive_patterns() {
        // Patterns without path separators should not be modified
        let glob = GlobSet::new(vec!["*.ts"]);
        let from_dir = Path::new("/repo");
        let to_dir = Path::new("/repo/packages/foo");
        let rebased = glob.rebase(from_dir, to_dir);
        // "*.ts" becomes "**/*.ts" via GlobSet::new, and has no path separator
        // before the **, so it should still match recursively
        assert!(rebased.is_match("src/foo.ts"));
    }
}
