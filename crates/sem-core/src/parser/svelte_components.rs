//! Which Svelte component a tag uses.
//!
//! `<Button />` in one `.svelte` file renders the component another file
//! defines, which the file's script names in an import:
//! `import Button from './Button.svelte'`. This pairs the two, so the graph
//! has an edge from each tag to the component it renders.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use crate::model::entity::SemanticEntity;
use crate::parser::import_resolution::normalize_repo_path;

/// The component a `.svelte` file defines.
pub(crate) const COMPONENT_FILE_TYPE: &str = "svelte_component_file";
/// A component's tag in another component's markup.
pub(crate) const COMPONENT_USE_TYPE: &str = "svelte_component";
pub(crate) const INSTANCE_SCRIPT_TYPE: &str = "svelte_instance_script";
pub(crate) const MODULE_SCRIPT_TYPE: &str = "svelte_module_script";

/// Whether [`component_edges`] owns the edges that start at this entity.
pub(crate) fn owns_edges_from(entity_type: &str) -> bool {
    matches!(entity_type, COMPONENT_FILE_TYPE | COMPONENT_USE_TYPE)
}

/// Whether a bare name anywhere in the corpus may mean this entity. A
/// component is reached only by importing its file, so `Button` in a Swift
/// view, say, is never `Button.svelte`.
pub(crate) fn is_bare_name(entity_type: &str) -> bool {
    entity_type != COMPONENT_FILE_TYPE
}

/// Edges `(from, to)` for every component tag whose import resolves to a
/// `.svelte` file in the corpus:
///
/// - from the tag to the component it renders;
/// - from the component whose markup holds the tag to that tag, so impact
///   carries on to whatever renders *that* component.
///
/// A tag that names anything else (a prop, a package's component, one
/// re-exported by a JS/TS file) gets no edge.
pub(crate) fn component_edges(entities: &[SemanticEntity]) -> Vec<(&str, &str)> {
    let mut components: HashMap<&str, &str> = HashMap::new();
    let mut scripts: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut uses: Vec<&SemanticEntity> = Vec::new();
    for entity in entities {
        let file_path = entity.file_path.as_str();
        match entity.entity_type.as_str() {
            COMPONENT_FILE_TYPE => {
                components.insert(file_path, &entity.id);
            }
            INSTANCE_SCRIPT_TYPE | MODULE_SCRIPT_TYPE => {
                scripts.entry(file_path).or_default().push(&entity.content);
            }
            COMPONENT_USE_TYPE => uses.push(entity),
            _ => {}
        }
    }
    if uses.is_empty() {
        return Vec::new();
    }

    let files = ComponentFiles::new(components.keys().copied());
    let users: HashSet<&str> = uses
        .iter()
        .map(|entity| entity.file_path.as_str())
        .collect();
    let imports: HashMap<&str, HashMap<&str, &str>> = users
        .into_iter()
        .map(|file_path| {
            let imported = scripts
                .get(file_path)
                .into_iter()
                .flatten()
                .flat_map(|script| component_imports(script))
                .filter_map(|(name, source)| Some((name, files.resolve(file_path, source)?)))
                .collect();
            (file_path, imported)
        })
        .collect();

    let mut edges = Vec::new();
    for entity in uses {
        let file_path = entity.file_path.as_str();
        // A tag's entity is named for it and its line: `Button@12`.
        let tag = entity.name.split('@').next().unwrap_or_default();
        let Some(target) = imports[file_path].get(tag) else {
            continue;
        };
        edges.push((entity.id.as_str(), components[target]));
        if let Some(&user) = components.get(file_path) {
            edges.push((user, entity.id.as_str()));
        }
    }
    edges
}

/// `(local name, source)` of each default import of a `.svelte` file.
fn component_imports(script: &str) -> impl Iterator<Item = (&str, &str)> {
    static IMPORT_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?m)(?:^|[;>])\s*import\s+([A-Za-z_$][\w$]*)(?:\s*,\s*\{[^}]*\})?\s*from\s*['"]([^'"]+\.svelte)['"]"#,
        )
        .unwrap()
    });

    IMPORT_RE
        .captures_iter(script)
        .filter(|cap| {
            let before = &script[..cap.get_match().start()];
            let in_block_comment = before.rfind("/*") > before.rfind("*/");
            !in_block_comment
        })
        .map(|cap| {
            let (_, [name, source]) = cap.extract();
            (name, source)
        })
}

/// The corpus's `.svelte` files, by path and by file name.
struct ComponentFiles<'a> {
    paths: HashSet<&'a str>,
    by_name: HashMap<&'a str, Vec<&'a str>>,
}

impl<'a> ComponentFiles<'a> {
    fn new(paths: impl Iterator<Item = &'a str>) -> Self {
        let paths: HashSet<&str> = paths.collect();
        let mut by_name: HashMap<&str, Vec<&str>> = HashMap::new();
        for path in &paths {
            by_name.entry(file_name(path)).or_default().push(path);
        }
        Self { paths, by_name }
    }

    fn resolve(&self, importer: &str, source: &str) -> Option<&'a str> {
        if source.starts_with("./") || source.starts_with("../") {
            let directory = Path::new(importer).parent()?;
            let path = normalize_repo_path(directory.join(source))?;
            return self.paths.get(path.as_str()).copied();
        }

        // An alias (`$lib/Button.svelte`). What it stands for is set in the
        // project's config, so go by its name: `$lib` is a directory `lib`,
        // in `src` if there is one, and `@` and `~` are by convention `src`
        // itself. A package's name has none of these marks, so its components
        // are never mistaken for the project's own.
        let (alias, rest) = source.split_once('/')?;
        let name = match alias {
            "@" | "~" | "#" => None,
            _ => Some(alias.strip_prefix(['$', '#', '~'])?),
        };
        let (in_src, named) = match name {
            Some(name) => (format!("src/{name}/{rest}"), Some(format!("{name}/{rest}"))),
            None => (format!("src/{rest}"), None),
        };
        for tail in std::iter::once(&in_src).chain(&named) {
            let mut matches: Vec<(usize, &'a str)> = self
                .ending_with(tail)
                .map(|path| (shared_directories(importer, path), path))
                .collect();
            // In a monorepo the alias is the importer's own package's, so the
            // nearest match wins. If two are as near, there is no telling
            // which.
            matches.sort_unstable_by(|a, b| b.cmp(a));
            match matches[..] {
                [] => continue,
                [(near, _), (next, _), ..] if near == next => return None,
                [(_, path), ..] => return Some(path),
            }
        }

        // The alias is named for something else (`$components` for
        // `src/lib/ui`), so take the rest of the path if only one file fits.
        let mut matches = self.ending_with(rest);
        matches.next().filter(|_| matches.next().is_none())
    }

    /// The files at `tail` in any directory.
    fn ending_with<'s>(&'s self, tail: &'s str) -> impl Iterator<Item = &'a str> + 's {
        self.by_name
            .get(file_name(tail))
            .into_iter()
            .flatten()
            .copied()
            .filter(move |path| {
                path.strip_suffix(tail)
                    .is_some_and(|root| root.is_empty() || root.ends_with('/'))
            })
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn shared_directories(a: &str, b: &str) -> usize {
    a.split('/')
        .zip(b.split('/'))
        .take_while(|(a, b)| a == b)
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve<'a>(files: &[&'a str], importer: &str, source: &str) -> Option<&'a str> {
        ComponentFiles::new(files.iter().copied()).resolve(importer, source)
    }

    #[test]
    fn finds_default_imports_of_svelte_files() {
        let script = r#"
            import Button from './Button.svelte';
            import Menu, { type Item } from "$lib/Menu.svelte";
            import { onMount } from 'svelte';
            import { state } from './state.svelte.ts';
            import type Dialog from './Dialog.svelte';
            // import Button from './Old.svelte';
            /*
            import Menu from './Old.svelte';
            */
        "#;
        assert_eq!(
            component_imports(script).collect::<Vec<_>>(),
            [("Button", "./Button.svelte"), ("Menu", "$lib/Menu.svelte")]
        );
    }

    #[test]
    fn resolves_relative_paths_exactly() {
        let files = ["src/a/Button.svelte", "src/b/Button.svelte"];
        let page = "src/a/Page.svelte";
        assert_eq!(resolve(&files, page, "./Button.svelte"), Some(files[0]));
        assert_eq!(resolve(&files, page, "../b/Button.svelte"), Some(files[1]));
        assert_eq!(resolve(&files, page, "../c/Button.svelte"), None);
    }

    #[test]
    fn resolves_aliases_by_name() {
        let files = ["src/lib/ui/Button.svelte", "src/routes/ui/Button.svelte"];
        let page = "src/routes/+page.svelte";
        assert_eq!(
            resolve(&files, page, "$lib/ui/Button.svelte"),
            Some(files[0])
        );
        assert_eq!(
            resolve(&files, page, "#lib/ui/Button.svelte"),
            Some(files[0])
        );
        assert_eq!(
            resolve(&files, page, "@/lib/ui/Button.svelte"),
            Some(files[0])
        );
        assert_eq!(resolve(&files, page, "$other/ui/Button.svelte"), None);
        // `glib` is not `lib`.
        let near_miss = ["src/glib/Button.svelte", "src/ui/Button.svelte"];
        assert_eq!(resolve(&near_miss, page, "$lib/Button.svelte"), None);
        // `$lib` is `src/lib`, even beside a nearer `lib`.
        let two = ["src/lib/Button.svelte", "src/routes/docs/lib/Button.svelte"];
        let docs = "src/routes/docs/+page.svelte";
        assert_eq!(resolve(&two, docs, "$lib/Button.svelte"), Some(two[0]));
    }

    #[test]
    fn resolves_an_alias_named_for_something_else() {
        let page = "src/routes/+page.svelte";
        let source = "$components/Button.svelte";
        let one = ["src/lib/ui/Button.svelte"];
        assert_eq!(resolve(&one, page, source), Some(one[0]));
        let two = ["src/lib/ui/Button.svelte", "src/lib/old/Button.svelte"];
        assert_eq!(resolve(&two, page, source), None);
    }

    #[test]
    fn resolves_an_alias_within_the_importers_package() {
        let files = [
            "apps/a/src/lib/Button.svelte",
            "apps/b/src/lib/Button.svelte",
        ];
        let source = "$lib/Button.svelte";
        assert_eq!(
            resolve(&files, "apps/b/src/routes/+page.svelte", source),
            Some(files[1])
        );
        assert_eq!(
            resolve(&files, "apps/c/src/routes/+page.svelte", source),
            None
        );
    }

    #[test]
    fn leaves_packages_alone() {
        let files = ["src/lib/Button.svelte", "src/lib/ui/Button.svelte"];
        let page = "src/routes/+page.svelte";
        assert_eq!(resolve(&files, page, "some-package/Button.svelte"), None);
        assert_eq!(resolve(&files, page, "@scope/ui/Button.svelte"), None);
    }
}
