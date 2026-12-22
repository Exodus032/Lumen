//! Regenerates `src/public_suffixes.txt` from the Public Suffix List:
//! `cargo run -p lumen-common --example public_suffixes -- <public_suffix_list.dat>`
//! (the format is described in `src/site.rs`).

use std::collections::{BTreeMap, BTreeSet};

fn main() {
    let list = std::env::args().nth(1).expect("path of the list");
    let list = std::fs::read_to_string(list).expect("readable list");
    let mut tlds: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for line in list.lines() {
        let Some(rule) = line.split_whitespace().next() else {
            continue;
        };
        if rule.starts_with("//") {
            continue;
        }
        let (mark, name) = match (rule.strip_prefix('!'), rule.strip_prefix("*.")) {
            (Some(name), _) => ("!", name),
            (_, Some(name)) => ("*.", name),
            _ => ("", rule),
        };
        let name = url::Host::parse(name).expect("domain name").to_string();
        match name.rsplit_once('.') {
            Some((rest, tld)) => {
                tlds.entry(tld.to_owned())
                    .or_default()
                    .insert(format!("{mark}{rest}"));
            }
            None => {
                let rules = tlds.entry(name).or_default();
                if mark == "*." {
                    rules.insert("*".to_owned());
                }
            }
        }
    }
    let mut out = String::new();
    for (tld, rules) in tlds {
        out.push_str(&tld);
        for rule in rules {
            out.push(' ');
            out.push_str(&rule);
        }
        out.push('\n');
    }
    std::fs::write(
        concat!(env!("CARGO_MANIFEST_DIR"), "/src/public_suffixes.txt"),
        out,
    )
    .expect("writable file");
}
