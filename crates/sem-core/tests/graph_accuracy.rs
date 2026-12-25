use sem_core::parser::graph::EntityGraph;
use sem_core::parser::plugins::create_default_registry;
use std::path::Path;

fn copy_fixtures(fixture_dir: &Path, target_dir: &Path) -> Vec<String> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(fixture_dir).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().into_string().unwrap();
        std::fs::copy(entry.path(), target_dir.join(&name)).unwrap();
        files.push(name);
    }
    files.sort();
    files
}

#[test]
fn graph_accuracy_python() {
    let fixture_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/python");
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();

    // Init git repo (EntityGraph::build requires it)
    std::process::Command::new("git")
        .args(["init"])
        .current_dir(root)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["config", "user.email", "test@test.com"])
        .current_dir(root)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(root)
        .output()
        .unwrap();

    let files = copy_fixtures(&fixture_dir, root);

    std::process::Command::new("git")
        .args(["add", "."])
        .current_dir(root)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["commit", "-m", "init"])
        .current_dir(root)
        .output()
        .unwrap();

    let registry = create_default_registry();
    let file_refs: Vec<String> = files.iter().map(|f| f.to_string()).collect();
    let (graph, _) = EntityGraph::build(root, &file_refs, &registry);

    let expected_edges: Vec<(&str, &str)> = vec![
        ("create_user", "User"),
        ("create_user", "get_connection"),
        ("create_user", "save_record"),
        ("create_admin", "Admin"),
        ("create_admin", "get_connection"),
        ("create_admin", "save_record"),
        ("list_users", "get_connection"),
        ("handle_signup", "create_user"),
        ("handle_admin_create", "create_admin"),
        ("handle_list", "list_users"),
    ];

    let false_positives: Vec<(&str, &str)> = vec![
        ("validate_request", "validate"),
        ("save_record", "create_user"),
        ("delete_record", "create_user"),
    ];

    let mut tp = 0;
    let mut fn_count = 0;
    for (from_pat, to_pat) in &expected_edges {
        let found = graph
            .edges
            .iter()
            .any(|e| e.from_entity.contains(from_pat) && e.to_entity.contains(to_pat));
        if found {
            tp += 1;
        } else {
            fn_count += 1;
        }
    }

    let mut fp = 0;
    for (from_pat, to_pat) in &false_positives {
        if graph
            .edges
            .iter()
            .any(|e| e.from_entity.contains(from_pat) && e.to_entity.contains(to_pat))
        {
            fp += 1;
        }
    }

    let recall = tp as f64 / (tp + fn_count) as f64;

    eprintln!(
        "Python: {}/{} recall ({:.0}%), {} FPs",
        tp,
        expected_edges.len(),
        recall * 100.0,
        fp
    );
    assert!(tp > 0, "Should find at least some expected edges");
}

#[test]
fn graph_accuracy_rust() {
    let fixture_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/rust");
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();

    std::process::Command::new("git")
        .args(["init"])
        .current_dir(root)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["config", "user.email", "test@test.com"])
        .current_dir(root)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(root)
        .output()
        .unwrap();

    let files = copy_fixtures(&fixture_dir, root);

    std::process::Command::new("git")
        .args(["add", "."])
        .current_dir(root)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["commit", "-m", "init"])
        .current_dir(root)
        .output()
        .unwrap();

    let registry = create_default_registry();
    let file_refs: Vec<String> = files.iter().map(|f| f.to_string()).collect();
    let (graph, _) = EntityGraph::build(root, &file_refs, &registry);

    let expected_edges: Vec<(&str, &str)> = vec![
        ("Parser::new", "Config"),
        ("Parser::parse", "Entity"),
        ("Parser::parse", "ParseError"),
        ("Parser::parse", "extract_entity"),
        ("extract_entity", "Entity"),
        ("validate_content", "ParseError"),
        ("main", "load_config"),
        ("main", "Parser"),
        ("main", "process_entities"),
        ("load_config", "Config"),
    ];

    let false_positives: Vec<(&str, &str)> =
        vec![("Config", "Parser"), ("Entity", "extract_entity")];

    let mut tp = 0;
    let mut fn_count = 0;
    for (from_pat, to_pat) in &expected_edges {
        let found = graph
            .edges
            .iter()
            .any(|e| e.from_entity.contains(from_pat) && e.to_entity.contains(to_pat));
        if found {
            tp += 1;
        } else {
            fn_count += 1;
        }
    }

    let mut fp = 0;
    for (from_pat, to_pat) in &false_positives {
        if graph
            .edges
            .iter()
            .any(|e| e.from_entity.contains(from_pat) && e.to_entity.contains(to_pat))
        {
            fp += 1;
        }
    }

    let recall = tp as f64 / (tp + fn_count) as f64;

    eprintln!(
        "Rust: {}/{} recall ({:.0}%), {} FPs",
        tp,
        expected_edges.len(),
        recall * 100.0,
        fp
    );
    assert!(tp > 0, "Should find at least some expected edges");
}

/// Regression for issue #471: building a graph over multiple Svelte components
/// in parallel triggered a SIGSEGV (invalid free) in the
/// tree-sitter-htmlx-svelte 0.1.8 grammar's scanner on Linux/glibc. Fixed by
/// bumping the grammar to 0.1.16. On macOS the bad free was tolerated by the
/// allocator, so this only fails on Linux/glibc CI; everywhere it at least
/// exercises the parallel Svelte parse path that used to crash.
#[test]
fn graph_svelte_parallel_no_crash_issue_471() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();

    for args in [
        vec!["init"],
        vec!["config", "user.email", "test@test.com"],
        vec!["config", "user.name", "Test"],
    ] {
        std::process::Command::new("git")
            .args(&args)
            .current_dir(root)
            .output()
            .unwrap();
    }

    // Enough components that the parallel (rayon) graph build parses several
    // .svelte files concurrently, which is where the grammar crashed.
    let component = r#"<script lang="ts">
  let count = 0;
  function handleLogoClick() {
    count += 1;
    console.log("clicked", count);
  }
</script>

<button on:click={handleLogoClick}>
  clicked {count} times
</button>

<style>
  button { color: blue; }
</style>
"#;
    let mut files = Vec::new();
    for i in 0..12 {
        let name = format!("Component{i}.svelte");
        std::fs::write(root.join(&name), component).unwrap();
        files.push(name);
    }

    std::process::Command::new("git")
        .args(["add", "."])
        .current_dir(root)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["commit", "-m", "init"])
        .current_dir(root)
        .output()
        .unwrap();

    let registry = create_default_registry();
    // Reaching past this call at all means no SIGSEGV during parallel parsing.
    let (graph, _) = EntityGraph::build(root, &files, &registry);

    // Sanity: the components were actually parsed, not silently skipped.
    assert!(
        graph.entities.values().any(|e| e.name == "handleLogoClick"),
        "expected handleLogoClick entity from parsed .svelte components"
    );
}

/// `(from, to)` entity ids of every edge, sorted.
fn edge_ids(graph: &EntityGraph) -> Vec<(String, String)> {
    let mut edges: Vec<(String, String)> = graph
        .edges
        .iter()
        .map(|edge| (edge.from_entity.to_string(), edge.to_entity.to_string()))
        .collect();
    edges.sort();
    edges
}

const SVELTE_CARD: &str = r#"<script lang="ts">
  import Button from './Button.svelte';
  import { Icon } from 'some-package';
</script>

<div>
  <Button>Save</Button>
  <Icon />
</div>
"#;

const SVELTE_PAGE: &str = r#"<script lang="ts">
  import Card from '$lib/Card.svelte';
</script>

{#if true}
  <Card />
{/if}
"#;

/// `<Button />` is a use of the component `Button.svelte` defines, and impact
/// carries on through the component that holds the tag.
#[test]
fn graph_svelte_component_tags_use_components() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir_all(root.join("src/lib")).unwrap();
    std::fs::create_dir_all(root.join("src/routes")).unwrap();
    std::fs::write(root.join("src/lib/Button.svelte"), "<button>ok</button>\n").unwrap();
    std::fs::write(root.join("src/lib/Card.svelte"), SVELTE_CARD).unwrap();
    std::fs::write(root.join("src/routes/+page.svelte"), SVELTE_PAGE).unwrap();
    let files = [
        "src/lib/Button.svelte",
        "src/lib/Card.svelte",
        "src/routes/+page.svelte",
    ]
    .map(String::from);

    let registry = create_default_registry();
    let (graph, _) = EntityGraph::build(root, &files, &registry);

    let button = "src/lib/Button.svelte::svelte_component_file::Button";
    let callers: Vec<(&str, usize)> = graph
        .get_dependents(button)
        .iter()
        .map(|entity| (entity.file_path.as_str(), entity.start_line))
        .collect();
    assert_eq!(callers, [("src/lib/Card.svelte", 7)]);

    let impact: Vec<&str> = graph
        .impact_analysis(button)
        .iter()
        .map(|entity| entity.name.as_str())
        .collect();
    assert_eq!(impact, ["Button@7", "Card", "Card@6", "+page"]);

    let (direct, _) = EntityGraph::build_direct_dependencies(root, &files, &registry, |entity| {
        entity.name == "Button@7"
    });
    assert_eq!(direct.edges.len(), 1);
    assert_eq!(direct.edges[0].to_entity.as_str(), button);
}

/// A component is reached only by importing its file: another language's
/// `Button`, or a tag nothing imports, isn't the one in `Button.svelte`.
#[test]
fn graph_svelte_components_are_not_bare_names() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let sources = [
        ("Button.svelte", "<button>ok</button>\n"),
        ("Page.svelte", "<Button />\n"),
        ("Form.swift", "struct Form {\n    func body() { Button() }\n}\n"),
        ("form.ts", "export function form() { return Button(); }\n"),
    ];
    for (path, source) in sources {
        std::fs::write(root.join(path), source).unwrap();
    }
    let files = sources.map(|(path, _)| path.to_string());
    let (graph, _) = EntityGraph::build(root, &files, &create_default_registry());
    assert_eq!(edge_ids(&graph), []);
}

/// Adding or removing a component changes what tags in unchanged files
/// render, so an incremental build must agree with a full one, and must say
/// which sources' edges it changed for the cache to save them.
#[test]
fn graph_svelte_component_edges_survive_incremental_builds() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let registry = create_default_registry();
    let button = "Button.svelte".to_string();
    let card = "Card.svelte".to_string();
    std::fs::write(root.join(&card), SVELTE_CARD).unwrap();

    let without = vec![card.clone()];
    let with = vec![button.clone(), card.clone()];
    let (graph, entities) = EntityGraph::build(root, &without, &registry);
    assert_eq!(edge_ids(&graph), []);

    std::fs::write(root.join(&button), "<button>ok</button>\n").unwrap();
    let (added, added_entities, metadata) = EntityGraph::build_incremental_with_metadata(
        root,
        &[button.clone()],
        &with,
        entities,
        graph.edges,
        Vec::new(),
        &registry,
    );
    let (full, _) = EntityGraph::build(root, &with, &registry);
    assert_eq!(full.edges.len(), 2);
    assert_eq!(edge_ids(&added), edge_ids(&full));
    for edge in &full.edges {
        assert!(metadata
            .recomputed_edge_source_ids
            .contains(&edge.from_entity.to_string()));
    }

    std::fs::remove_file(root.join(&button)).unwrap();
    let (gone, kept): (Vec<_>, Vec<_>) = added_entities
        .into_iter()
        .partition(|entity| entity.file_path == button);
    let (removed, _, _) = EntityGraph::build_incremental_with_metadata(
        root,
        &[button],
        &without,
        kept,
        added.edges,
        gone,
        &registry,
    );
    assert_eq!(edge_ids(&removed), []);
}
