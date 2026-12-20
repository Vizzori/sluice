//! The rules of `docs/CODE-STYLE.md` that neither the compiler nor clippy can hold: how long a
//! file may grow, how many files a package may have, which package may use which, that no two
//! modules use each other, and that nothing is re-exported.
//!
//! A limit says when to split, never where; `docs/CODE-STYLE.md` has the rest. There is no list
//! of exceptions, and making one is not how a change lands.
//!
//! The files are read as Rust tokens, so nothing in a comment or a string counts, and a path
//! inside a macro does. Every check also runs on a small tree that breaks it: a check that has
//! stopped finding anything looks just like a tree with nothing to find.

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::Path,
};

use proc_macro2::{Delimiter, TokenStream, TokenTree};

/// The most lines a file may have, its unit tests not counted.
const MAX_FILE_LINES: usize = 400;
/// The most files a package (a directory) may have, its `mod.rs` not counted.
const MAX_PACKAGE_FILES: usize = 5;

/// What stands directly in `src/`, the foundation first. A package may use only those in the rows
/// above its own, so a row is also a promise: nothing in it knows of anything below.
const LAYERS: &[&[&str]] = &[
    &["kernel"],
    &["config", "net", "store"],
    &["prices"],
    &["admin"],
    &["ops", "parts"],
    &["main"],
];

/// The source files by their path in `src/`, with forward slashes.
type Tree = BTreeMap<String, String>;
/// A module by its path, such as `store::teams`. `main.rs` is `main`.
type Module = Vec<String>;
type Uses = BTreeSet<(Module, Module)>;

#[test]
fn the_source_keeps_the_rules() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut tree = Tree::new();
    read(&src, "", &mut tree).expect("the source files");
    let found = problems(&tree, LAYERS);
    assert!(found.is_empty(), "\n  {}\n", found.join("\n  "));
}

fn read(dir: &Path, prefix: &str, tree: &mut Tree) -> io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = format!("{prefix}{}", entry.file_name().to_string_lossy());
        if entry.file_type()?.is_dir() {
            read(&entry.path(), &format!("{path}/"), tree)?;
        } else {
            tree.insert(path, std::fs::read_to_string(entry.path())?);
        }
    }
    Ok(())
}

fn problems(tree: &Tree, layers: &[&[&str]]) -> Vec<String> {
    let mut found = long_files(tree);
    found.extend(full_packages(tree));
    let modules: BTreeSet<Module> = tree.keys().map(|path| module(path)).collect();
    let mut uses = Uses::new();
    for (path, text) in tree {
        let Ok(tokens) = production(text).parse::<TokenStream>() else {
            found.push(format!("{path} is no Rust"));
            continue;
        };
        if re_exports(&tokens) {
            found.push(format!("{path} re-exports what another module has"));
        }
        if path.ends_with("mod.rs") && !lists_modules(&tokens) {
            found.push(format!("{path} holds more than its list of modules"));
        }
        let from = module(path);
        let mut named = Vec::new();
        paths_in(&tokens, &from, &mut named);
        let used = named.iter().map(|path| resolve(path, &modules));
        uses.extend(used.filter(|to| *to != from).map(|to| (from.clone(), to)));
    }
    found.extend(layering(&modules, &uses, layers));
    found.extend(cycles(&uses));
    found
}

/// The file without its unit tests, which clippy's `items_after_test_module` keeps at its end.
fn production(text: &str) -> &str {
    text.split_once("\n#[cfg(test)]\n")
        .map_or(text, |(before, _)| before)
}

fn long_files(tree: &Tree) -> Vec<String> {
    tree.iter()
        .map(|(path, text)| (path, production(text).lines().count()))
        .filter(|(_, lines)| *lines > MAX_FILE_LINES)
        .map(|(path, lines)| format!("{path} has {lines} lines, more than {MAX_FILE_LINES}"))
        .collect()
}

fn full_packages(tree: &Tree) -> Vec<String> {
    let mut packages: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for path in tree.keys() {
        let (package, file) = path.rsplit_once('/').unwrap_or(("", path));
        if file != "mod.rs" {
            packages.entry(package).or_default().push(file);
        }
    }
    packages
        .iter()
        .map(|(package, files)| (package, files.len()))
        .filter(|(_, files)| *files > MAX_PACKAGE_FILES)
        .map(|(package, files)| {
            format!("src/{package} has {files} files, more than {MAX_PACKAGE_FILES}")
        })
        .collect()
}

fn module(path: &str) -> Module {
    let path = path.trim_end_matches(".rs").trim_end_matches("/mod");
    path.split('/').map(String::from).collect()
}

/// `pub use`, `pub(crate) use` and the like, anywhere in the file.
fn re_exports(tokens: &TokenStream) -> bool {
    let tokens: Vec<TokenTree> = tokens.clone().into_iter().collect();
    let here = tokens.iter().enumerate().any(|(i, token)| {
        let mut next = tokens.iter().skip(i).skip(1);
        let visible = is_word(token, "pub");
        let after = next.next();
        let after = match after {
            Some(TokenTree::Group(_)) => next.next(),
            other => other,
        };
        visible && after.is_some_and(|t| is_word(t, "use"))
    });
    here || groups(&tokens).any(|inside| re_exports(&inside))
}

/// Whether there is nothing here but `mod name;` and `pub mod name;`, under a comment.
fn lists_modules(tokens: &TokenStream) -> bool {
    let mut names_next = false;
    tokens.clone().into_iter().all(|token| match token {
        TokenTree::Ident(word) => {
            let named = names_next;
            names_next = word == "mod";
            named || word == "mod" || word == "pub"
        }
        TokenTree::Group(group) => group.delimiter() == Delimiter::Bracket,
        TokenTree::Punct(_) => true,
        TokenTree::Literal(_) => false,
    })
}

/// Every path in `tokens` that begins in this crate, from the crate's root.
fn paths_in(tokens: &TokenStream, from: &Module, named: &mut Vec<Module>) {
    let tokens: Vec<TokenTree> = tokens.clone().into_iter().collect();
    let parent = || from.iter().take(from.len().saturating_sub(1)).cloned();
    for (i, token) in tokens.iter().enumerate() {
        let start: Module = match token {
            t if is_word(t, "crate") => Vec::new(),
            t if is_word(t, "super") => parent().collect(),
            t if is_word(t, "self") => from.clone(),
            _ => continue,
        };
        let rest: Vec<&TokenTree> = tokens.iter().skip(i).skip(1).collect();
        // Alone, as in `pub(super)`, the word says who may see and not what is used.
        if rest.first().is_some_and(|t| is_colon(t)) {
            follow(start, &rest, named);
        }
    }
    for inside in groups(&tokens) {
        paths_in(&inside, from, named);
    }
}

/// Follow a path on from `path`, into every branch of its braces.
fn follow(mut path: Module, rest: &[&TokenTree], named: &mut Vec<Module>) {
    let [first, second, next, rest @ ..] = rest else {
        return named.push(path);
    };
    if !is_colon(first) || !is_colon(second) {
        return named.push(path);
    }
    match next {
        TokenTree::Ident(word) if word == "super" => {
            path.pop();
            follow(path, rest, named);
        }
        TokenTree::Ident(word) => {
            path.push(word.to_string());
            follow(path, rest, named);
        }
        TokenTree::Group(group) => {
            let inside: Vec<TokenTree> = group.stream().into_iter().collect();
            let is_comma = |t: &TokenTree| matches!(t, TokenTree::Punct(p) if p.as_char() == ',');
            for branch in inside.split(is_comma) {
                if let [TokenTree::Ident(word), rest @ ..] = branch {
                    let mut path = path.clone();
                    if word != "self" {
                        path.push(word.to_string());
                    }
                    follow(path, &rest.iter().collect::<Vec<_>>(), named);
                }
            }
        }
        TokenTree::Punct(_) | TokenTree::Literal(_) => named.push(path),
    }
}

fn is_word(token: &TokenTree, word: &str) -> bool {
    matches!(token, TokenTree::Ident(i) if i == word)
}

fn is_colon(token: &TokenTree) -> bool {
    matches!(token, TokenTree::Punct(p) if p.as_char() == ':')
}

fn groups(tokens: &[TokenTree]) -> impl Iterator<Item = TokenStream> {
    tokens.iter().filter_map(|token| match token {
        TokenTree::Group(group) => Some(group.stream()),
        TokenTree::Ident(_) | TokenTree::Punct(_) | TokenTree::Literal(_) => None,
    })
}

/// The module that has what `path` names. What no file's module has is in `main.rs`.
fn resolve(path: &Module, modules: &BTreeSet<Module>) -> Module {
    let mut module = path.clone();
    while !module.is_empty() && !modules.contains(&module) {
        module.pop();
    }
    if module.is_empty() {
        module.push("main".into());
    }
    module
}

fn layering(modules: &BTreeSet<Module>, uses: &Uses, layers: &[&[&str]]) -> Vec<String> {
    let row = |name: &str| layers.iter().position(|row| row.contains(&name));
    let top = |module: &Module| module.first().cloned().unwrap_or_default();
    let packages: BTreeSet<String> = modules.iter().map(top).collect();
    let mut found: Vec<String> = packages
        .iter()
        .filter(|name| row(name).is_none())
        .map(|name| format!("src/{name} stands in no row of LAYERS"))
        .collect();
    let gone = layers.iter().copied().flatten();
    let gone = gone.filter(|name| !packages.contains(**name));
    found.extend(gone.map(|name| format!("LAYERS has {name}, which is not in src/")));
    for (from, to) in uses {
        let (above, below) = (row(&top(to)), row(&top(from)));
        if top(from) != top(to) && above.is_some() && above >= below {
            let (from, to) = (from.join("::"), to.join("::"));
            found.push(format!("{from} uses {to}, which stands in no row above it"));
        }
    }
    found
}

/// The modules that use each other, directly or through others.
fn cycles(uses: &Uses) -> Option<String> {
    let mut left = uses.clone();
    loop {
        // A module that uses nothing, or that nothing uses, is on no cycle.
        let users: BTreeSet<Module> = left.iter().map(|(from, _)| from.clone()).collect();
        let used: BTreeSet<Module> = left.iter().map(|(_, to)| to.clone()).collect();
        let before = left.len();
        left.retain(|(from, to)| users.contains(to) && used.contains(from));
        if left.is_empty() {
            return None;
        }
        if left.len() == before {
            let edges = left.iter().map(|(a, b)| (a.join("::"), b.join("::")));
            let edges: Vec<String> = edges.map(|(a, b)| format!("{a} -> {b}")).collect();
            return Some(format!("modules use each other: {}", edges.join(", ")));
        }
    }
}

/// The problems of a tree with these files, whose layers are `low`, `high` and `main`.
fn problems_of(files: &[(&str, &str)]) -> Vec<String> {
    let sound = [
        ("main.rs", "mod high;\nmod low;\nfn main() {}"),
        ("low.rs", ""),
        ("high.rs", ""),
    ];
    let tree = sound.iter().chain(files);
    let tree = tree.map(|(path, text)| (path.to_string(), text.to_string()));
    problems(&tree.collect(), &[&["low"], &["high"], &["main"]])
}

#[test]
fn a_tree_that_keeps_the_rules_has_no_problem() {
    let files = [
        ("high/mod.rs", "//! A package.\n\npub mod a;\npub mod b;\n"),
        (
            "high/a.rs",
            "use crate::low;\nuse super::b::Thing;\npub(super) fn f() {}",
        ),
        (
            "high/b.rs",
            "// crate::high::a\nconst A: &str = \"crate::high::a\";",
        ),
        (
            "low.rs",
            "\n#[cfg(test)]\nmod tests { use crate::high::b; }",
        ),
    ];
    assert_eq!(problems_of(&files), Vec::<String>::new());
}

#[test]
fn a_file_over_the_limit_is_found_and_its_tests_are_not_counted() {
    let lines = |n| "// a line\n".repeat(n);
    let with_tests = |n| format!("{}\n#[cfg(test)]\nmod tests {{\n{}}}", lines(n), lines(300));
    let at_most = with_tests(MAX_FILE_LINES);
    assert_eq!(problems_of(&[("low.rs", &at_most)]), Vec::<String>::new());
    let over = problems_of(&[("low.rs", &format!("\n{at_most}"))]);
    assert_eq!(over, ["low.rs has 401 lines, more than 400"]);
}

#[test]
fn a_package_over_the_limit_is_found() {
    let files = ["mod.rs", "a.rs", "b.rs", "c.rs", "d.rs", "e.rs", "f/g.rs"];
    let files = files.map(|f| format!("high/{f}"));
    let mut files: Vec<(&str, &str)> = files.iter().map(|f| (f.as_str(), "")).collect();
    assert_eq!(problems_of(&files), Vec::<String>::new());
    files.push(("high/h.rs", ""));
    assert_eq!(problems_of(&files), ["src/high has 6 files, more than 5"]);
}

#[test]
fn a_re_export_is_found() {
    for export in [
        "pub use a::A;",
        "pub(crate) use a::A;",
        "mod inner { pub(super) use std::fmt; }",
    ] {
        let found = problems_of(&[("low.rs", export)]);
        assert_eq!(found, ["low.rs re-exports what another module has"]);
    }
    let found = problems_of(&[("high/mod.rs", "mod a;\nfn f() {}"), ("high/a.rs", "")]);
    assert_eq!(found, ["high/mod.rs holds more than its list of modules"]);
}

#[test]
fn a_use_that_goes_up_is_found_however_it_is_written() {
    for used in [
        "use crate::high;",
        "use crate::{high::{self, X}};",
        "use super::high::X;",
        "fn f() { crate::high::x() }",
        "fn f() { println!(\"{}\", crate::high::X) }",
    ] {
        let found = problems_of(&[("low.rs", used)]);
        assert_eq!(
            found,
            ["low uses high, which stands in no row above it"],
            "{used}"
        );
    }
    let found = problems_of(&[("low.rs", "use crate::Cli;")]);
    assert_eq!(found, ["low uses main, which stands in no row above it"]);
}

#[test]
fn a_package_with_no_row_and_a_row_with_no_package_are_found() {
    let found = problems_of(&[("new.rs", "")]);
    assert_eq!(found, ["src/new stands in no row of LAYERS"]);
    let only_main = Tree::from([("main.rs".into(), String::new())]);
    let found = problems(&only_main, &[&["low"], &["main"]]);
    assert_eq!(found, ["LAYERS has low, which is not in src/"]);
}

#[test]
fn modules_that_use_each_other_are_found() {
    let files = [
        ("high/a.rs", "use super::b::B;"),
        ("high/b.rs", "use crate::{high::c::C, low};"),
        ("high/c.rs", "use super::a::A;"),
        ("high/d.rs", "use super::a::A;"),
    ];
    assert_eq!(
        problems_of(&files),
        ["modules use each other: high::a -> high::b, high::b -> high::c, high::c -> high::a"]
    );
}

#[test]
fn a_file_that_cannot_be_read_as_rust_is_found() {
    assert_eq!(problems_of(&[("low.rs", "fn f( {")]), ["low.rs is no Rust"]);
}
