//! cargo test --locked --test architecture -- --nocapture
//! Explicit module paths, imports, root re-exports and paths inside macro inputs.
//! No macro expansion, bare glob resolution, or inference of runtime calls.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};
use syn::{
    Attribute, Item, UseTree,
    buffer::{Cursor, TokenBuffer},
    visit::{self, Visit},
};

type Names = BTreeSet<String>;
type Graph = BTreeMap<String, Names>;
type Roots = BTreeMap<String, String>;

fn test_only(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path()
            .segments
            .last()
            .is_some_and(|s| s.ident == "test")
            || attr.path().is_ident("cfg")
                && attr.parse_args::<syn::Ident>().is_ok_and(|id| id == "test")
    })
}

fn modules(items: &[Item]) -> impl Iterator<Item = &syn::ItemMod> {
    items.iter().filter_map(|item| match item {
        Item::Mod(m) if !test_only(&m.attrs) => Some(m),
        _ => None,
    })
}

// Include the library's explicit public re-exports, such as
// pub use error::{Error, Result}, in paths starting with crate::.
fn roots(items: &[Item]) -> Roots {
    fn export(tree: &UseTree, owner: &str, roots: &mut Roots) {
        let name = match tree {
            UseTree::Name(n) => &n.ident,
            UseTree::Rename(r) => &r.rename,
            UseTree::Group(g) => return g.items.iter().for_each(|t| export(t, owner, roots)),
            _ => return,
        };
        roots.insert(name.to_string(), owner.to_owned());
    }
    let mut roots: Roots = modules(items)
        .map(|m| (m.ident.to_string(), m.ident.to_string()))
        .collect();
    for item in items {
        if let Item::Use(u) = item
            && !test_only(&u.attrs)
            && matches!(u.vis, syn::Visibility::Public(_))
            && let UseTree::Path(path) = &u.tree
            && roots.contains_key(&path.ident.to_string())
        {
            export(&path.tree, &path.ident.to_string(), &mut roots);
        }
    }
    roots
}

struct Imports<'a> {
    roots: &'a Roots,
    local: &'a Names,
    edges: Names,
}

impl Imports<'_> {
    fn record(&mut self, id: &syn::Ident, absolute: bool) {
        let name = id.to_string();
        if name == "bit_api" {
            self.edges.insert("lib".to_owned());
        }
        // keys::admin and market::catalog shadow identically named root modules.
        if let Some(owner) = self.roots.get(&name)
            && (absolute || (owner == &name && !self.local.contains(&name)))
        {
            self.edges.insert(owner.clone());
        }
    }

    // json! object bodies are token trees, not Rust expressions. Walk their
    // groups and consume each qualified path once, ignoring string literals.
    fn macro_paths(&mut self, mut cursor: Cursor<'_>) {
        while !cursor.eof() {
            if let Some((group, _, _, rest)) = cursor.any_group() {
                self.macro_paths(group);
                cursor = rest;
                continue;
            }
            let Some((first, after_first)) = cursor.ident() else {
                cursor = cursor.token_tree().unwrap().1;
                continue;
            };
            let mut rest = after_first;
            let mut root = first.clone();
            while let Some((a, next)) = rest.punct()
                && a.as_char() == ':'
                && let Some((b, next)) = next.punct()
                && b.as_char() == ':'
                && let Some((id, next)) = next.ident()
            {
                if root == "crate" || root == "super" {
                    root = id;
                }
                rest = next;
            }
            if rest != after_first {
                self.record(&root, first == "crate");
            }
            cursor = rest;
        }
    }

    fn import(&mut self, tree: &UseTree, absolute: bool) {
        match tree {
            UseTree::Path(p) if p.ident == "crate" => self.import(&p.tree, true),
            UseTree::Path(p) if p.ident == "super" => self.import(&p.tree, false),
            UseTree::Path(p) => self.record(&p.ident, absolute),
            UseTree::Name(n) => self.record(&n.ident, absolute),
            UseTree::Rename(r) => self.record(&r.ident, absolute),
            UseTree::Group(g) => g.items.iter().for_each(|t| self.import(t, absolute)),
            UseTree::Glob(_) => {}
        }
    }
}

impl<'ast> Visit<'ast> for Imports<'_> {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        if !test_only(&item.attrs) {
            visit::visit_item_mod(self, item);
        }
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        if !test_only(&item.attrs) {
            visit::visit_item_fn(self, item);
        }
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        if !test_only(&item.attrs) {
            visit::visit_impl_item_fn(self, item);
        }
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        if !test_only(&item.attrs) {
            self.import(&item.tree, false);
        }
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        self.macro_paths(TokenBuffer::new2(mac.tokens.clone()).begin());
        visit::visit_macro(self, mac);
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        if path.segments.len() > 1 {
            let mut parts = path.segments.iter().map(|s| &s.ident);
            if let Some(id) = parts.find(|id| *id != "super" && *id != "crate") {
                self.record(id, path.segments[0].ident == "crate");
            }
        }
        visit::visit_path(self, path);
    }
}

fn source(path: &Path) -> syn::File {
    syn::parse_file(&fs::read_to_string(path).unwrap()).unwrap_or_else(|e| panic!("{path:?}: {e}"))
}

fn scan(items: &[Item], dir: &Path, roots: &Roots, locals: &Names, graph: &mut Graph) {
    let mut names = locals.clone();
    if dir != Path::new("src") {
        names.extend(modules(items).map(|m| m.ident.to_string()));
    }
    let mut imports = Imports {
        roots,
        local: &names,
        edges: Names::new(),
    };
    for item in items {
        if !matches!(item, Item::Mod(_)) {
            imports.visit_item(item);
        }
    }
    let owner = dir
        .strip_prefix("src")
        .unwrap()
        .iter()
        .next()
        .map_or("lib", |name| name.to_str().unwrap());
    imports.edges.remove(owner);
    graph.entry(owner.into()).or_default().extend(imports.edges);
    for m in modules(items) {
        let child = dir.join(m.ident.to_string());
        if let Some((_, inner)) = &m.content {
            scan(inner, &child, roots, &names, graph);
            continue;
        }
        let mut path = child.with_extension("rs");
        if !path.exists() {
            path = child.join("mod.rs");
        }
        scan(&source(&path).items, &child, roots, &names, graph);
    }
}

#[test]
fn module_boundaries() {
    let lib = source(Path::new("src/lib.rs"));
    let roots = roots(&lib.items);
    let mut graph = Graph::new();
    scan(
        &lib.items,
        Path::new("src"),
        &roots,
        &Names::new(),
        &mut graph,
    );
    scan(
        &source(Path::new("src/main.rs")).items,
        Path::new("src/main"),
        &roots,
        &Names::new(),
        &mut graph,
    );
    check_foundations(&graph);
    check_directions(&graph);
    check_mutual_dependencies(&graph);
}

fn check_foundations(graph: &Graph) {
    for layer in ["calendar", "config", "identifiers", "logging"] {
        assert!(
            graph[layer].is_empty(),
            "{layer} depends on {:?}",
            graph[layer]
        );
    }
    for (layer, allowed) in [
        ("api_fields", "error"),
        ("outbound", "error"),
        ("error", "logging"),
    ] {
        assert!(
            graph[layer].iter().all(|edge| edge == allowed),
            "{layer} should only depend on {allowed}, found {:?}",
            graph[layer]
        );
    }
    for (owner, edges) in graph {
        assert!(
            owner == "lib" || !edges.contains("portal"),
            "{owner} depends on the portal dispatcher. Use api_fields or site for shared contracts"
        );
    }
}

fn check_directions(graph: &Graph) {
    let forbid = |owners: &[&str], targets: &[&str], reason: &str| {
        for &owner in owners {
            for &target in targets {
                assert!(
                    !graph[owner].contains(target),
                    "{owner} depends on {target}. {reason}"
                );
            }
        }
    };
    forbid(
        &["storage"],
        &["db", "pool", "reports", "monitor"],
        "Keep schema, projections and account IDs in storage",
    );
    forbid(
        &["db"],
        &["monitor", "reports"],
        "Install projections via storage",
    );
    forbid(&["pool"], &["reports"], "Read usage through storage::daily");
    forbid(
        &["reports", "wallet"],
        &["pool"],
        "Use storage::account_ids for persisted account markers",
    );
    forbid(
        &["staff"],
        &["funds", "statements"],
        "Dispatch finance routes in portal",
    );
    forbid(
        &["payment"],
        &["checkout", "orders"],
        "Keep order processing above payment",
    );
    forbid(
        &["checkout"],
        &["orders"],
        "Only orders orchestrates payment callbacks",
    );
    forbid(
        &["subscriptions"],
        &["checkout", "payment"],
        "Compose subscription offers in checkout",
    );
    forbid(
        &["db", "mail", "sms", "keys"],
        &["auth"],
        "Use identifiers for opaque IDs",
    );
    forbid(
        &["auth", "channels"],
        &["privacy"],
        "Use sha256_hex for text digests",
    );
    forbid(
        &["wallet", "keys", "rewards", "teams", "statements"],
        &["reports"],
        "Use calendar for business dates",
    );
    forbid(&["pricing"], &["wallet"], "Dispatch subsidies in portal");
    forbid(
        &[
            "sms", "privacy", "payment", "orders", "keys", "staff", "cases",
        ],
        &["channels"],
        "Use outbound for HTTP and api_fields for lists",
    );
    forbid(
        &["sms"],
        &["verification", "registration", "db", "storage"],
        "Pass the prepared SMS configuration",
    );
    forbid(
        &[
            "wallet",
            "statements",
            "pricing",
            "privacy",
            "protocol",
            "gemini",
        ],
        &["gateway"],
        "Use protocol, wallet::observation or outbound",
    );
}

fn check_mutual_dependencies(graph: &Graph) {
    let mut mutual = BTreeSet::new();
    for (owner, edges) in graph {
        println!("{owner} -> {edges:?}");
        for other in edges {
            if owner < other && graph[other].contains(owner) {
                println!("{owner} <-> {other}");
                mutual.insert((owner.as_str(), other.as_str()));
            }
        }
    }
    // Outstanding references, including edition's public re-exports. Remove a
    // pair when breaking the dependency so it cannot silently return later.
    let remaining: &[(&str, &[&str])] = &[
        ("anthropic", &["gateway"]),
        ("auth", &["edition"]),
        (
            "catalog",
            &["channels", "keys", "monitor", "pool", "pricing"],
        ),
        (
            "channels",
            &["edition", "gateway", "market", "pool", "pricing", "sharing"],
        ),
        ("db", &["wallet"]),
        ("disk", &["market", "privacy"]),
        (
            "edition",
            &[
                "gateway",
                "market",
                "payment",
                "registration",
                "storage",
                "verification",
            ],
        ),
        ("gateway", &["market", "monitor", "pool"]),
        ("market", &["sharing"]),
        ("pool", &["pricing"]),
        ("referrals", &["wallet"]),
        ("rewards", &["wallet"]),
        ("storage", &["wallet"]),
        ("subscriptions", &["wallet"]),
        ("teams", &["wallet"]),
    ];
    let known: BTreeSet<_> = remaining
        .iter()
        .flat_map(|&(owner, others)| others.iter().map(move |&other| (owner, other)))
        .collect();
    assert!(
        mutual.is_subset(&known),
        "new mutual dependencies: {:?}",
        mutual.difference(&known)
    );
    assert!(
        known.is_subset(&mutual),
        "retire resolved pairs from this list: {:?}",
        known.difference(&mutual)
    );
}

#[test]
fn distinguishes_qualified_imports_from_local_and_test_paths() {
    let file = syn::parse_file(
        r#"
        mod admin {}
        pub use crate::{db::{one, rows}, payment as checkout};
        fn current() {
            admin::local();
            gateway::work();
            json!({"x": [crate::sms::providers(), other::wallet::lookup(), "wallet::text"]});
        }
        #[cfg(test)] mod tests { use crate::wallet; }
        #[test] fn sample() { crate::wallet::fixture(); }
    "#,
    )
    .unwrap();
    let roots = ["admin", "db", "payment", "gateway", "wallet", "sms"]
        .map(|s| (s.to_owned(), s.to_owned()))
        .into();
    let mut graph = Graph::new();
    scan(
        &file.items,
        Path::new("src/keys"),
        &roots,
        &Names::new(),
        &mut graph,
    );
    assert_eq!(
        graph["keys"],
        Names::from(["db", "gateway", "payment", "sms"].map(String::from))
    );
}

#[test]
fn inline_modules_own_their_imports_including_root_reexports() {
    let file = syn::parse_file(
        r#"
        mod error {}
        pub use error::{Error, Result as Outcome};
        mod portal {}
        mod sms {
            use crate::Outcome;
            fn deliver() { crate::portal::handle(); }
        }
    "#,
    )
    .unwrap();
    let mut graph = Graph::new();
    scan(
        &file.items,
        Path::new("src"),
        &roots(&file.items),
        &Names::new(),
        &mut graph,
    );
    assert_eq!(
        graph["sms"],
        Names::from(["error", "portal"].map(String::from))
    );
    assert_eq!(graph["lib"], Names::from(["error".to_owned()]));
}
