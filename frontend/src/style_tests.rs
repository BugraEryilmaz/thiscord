//! Selector shapes that once made every change in a long message list restyle
//! the whole list or document (docs/client-performance.md).

/// Selector lists of the stylesheet, without comments.
fn selectors() -> Vec<String> {
    let mut css = String::new();
    // Source globs contain comment markers.
    let source = include_str!("../style.css").replace("**/*", "");
    for (index, part) in source.split("/*").enumerate() {
        css.push_str(if index == 0 {
            part
        } else {
            part.split_once("*/").expect("unterminated comment").1
        });
    }
    let mut found = vec![];
    for block in css.split('{') {
        let head = block.rsplit(['}', ';']).next().unwrap_or_default().trim();
        if !head.is_empty() && !head.starts_with('@') {
            found.push(head.to_owned());
        }
    }
    found
}

/// Splits at top-level commas, leaving those inside parentheses.
fn alternatives(selector: &str) -> Vec<String> {
    let (mut depth, mut out) = (0, vec![String::new()]);
    for c in selector.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        if c == ',' && depth == 0 {
            out.push(String::new());
        } else {
            out.last_mut().unwrap().push(c);
        }
    }
    out
}

/// `* + *` and `* ~ *` apply to any element, so inserting or removing one
/// anywhere makes the browser recheck its following siblings' subtrees.
fn restyles_siblings(selector: &str) -> bool {
    let last: Vec<_> = selector.split_whitespace().rev().take(3).collect();
    matches!(last[..], ["*", "+" | "~", "*"])
}

/// `:has()` on an ancestor of the message list is rechecked on every change.
fn watches_document(selector: &str) -> bool {
    selector.split_whitespace().any(|compound| {
        compound.contains(":has(")
            && ["html", "body", ":root", ".app-shell", ".app-main", "main"]
                .iter()
                .any(|root| {
                    compound
                        .strip_prefix(root)
                        .is_some_and(|rest| rest.starts_with(['.', ':', '[']))
                })
    })
}

#[test]
fn detects_the_costly_shapes() {
    assert!(restyles_siblings(".settings-content > * + *"));
    assert!(!restyles_siblings(".a > * + .b"));
    assert!(!restyles_siblings(".a + *"));
    assert!(watches_document(".app-shell.in-voice:has(.user-dock .x)"));
    assert!(watches_document("html:has(.y) body"));
    assert!(!watches_document(".media-bar:has(.z)"));
}

#[test]
fn stylesheet_changes_stay_local() {
    let all: Vec<_> = selectors().iter().flat_map(|s| alternatives(s)).collect();
    assert!(all.len() > 500, "the stylesheet was not parsed");
    let costly: Vec<_> = all
        .iter()
        .filter(|s| restyles_siblings(s) || watches_document(s))
        .collect();
    assert!(
        costly.is_empty(),
        "restyle the whole list or document: {costly:#?}"
    );
}
