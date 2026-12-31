//! Import maps (HTML §8.1.5.3, site compat 2026-12-09): parsing, merging
//! and bare-specifier resolution. The map is parsed in Rust (a tiny JSON
//! reader) because `<script type="importmap">` registers outside any
//! script entry.

use std::collections::HashMap;
use std::rc::Weak;
use std::sync::Arc;

use lumen_common::Url;
use rquickjs::function::Opt;
use rquickjs::module::Declared;
use rquickjs::{Coerced, Ctx, Exception, Function, Module};

use crate::shared::Shared;

/// One specifier map, longest key first. `None` values are entries that
/// failed to parse (resolving them throws, as specified).
type SpecifierMap = Vec<(String, Option<Url>)>;

#[derive(Clone, Default)]
pub(crate) struct ImportMap {
    imports: SpecifierMap,
    /// Scope prefix (a URL string), longest first.
    scopes: Vec<(String, SpecifierMap)>,
    /// Module URL → `integrity` metadata.
    pub integrity: Arc<HashMap<String, String>>,
}

/// Minimal JSON value (only what import maps need is kept).
/// Deepest nesting of objects and arrays (Blink's limit).
const MAX_DEPTH: u32 = 1000;

enum Json {
    Str(String),
    Obj(Vec<(String, Json)>),
    Other,
}

struct Reader<'a> {
    s: &'a [u8],
    i: usize,
    /// Objects and arrays open.
    depth: u32,
}

impl Reader<'_> {
    fn ws(&mut self) {
        while self.s.get(self.i).is_some_and(|c| c.is_ascii_whitespace()) {
            self.i += 1;
        }
    }

    fn eat(&mut self, c: u8) -> Option<()> {
        self.ws();
        (self.s.get(self.i) == Some(&c)).then(|| self.i += 1)
    }

    fn string(&mut self) -> Option<String> {
        self.eat(b'"')?;
        let mut out = Vec::new();
        loop {
            let c = *self.s.get(self.i)?;
            self.i += 1;
            match c {
                b'"' => return String::from_utf8(out).ok(),
                b'\\' => {
                    let e = *self.s.get(self.i)?;
                    self.i += 1;
                    let ch = match e {
                        b'n' => '\n',
                        b't' => '\t',
                        b'r' => '\r',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'u' => {
                            let hex = std::str::from_utf8(self.s.get(self.i..self.i + 4)?).ok()?;
                            self.i += 4;
                            let mut cp = u32::from_str_radix(hex, 16).ok()?;
                            if (0xD800..0xDC00).contains(&cp)
                                && self.s.get(self.i..self.i + 2) == Some(b"\\u")
                            {
                                let lo = std::str::from_utf8(self.s.get(self.i + 2..self.i + 6)?)
                                    .ok()?;
                                let lo = u32::from_str_radix(lo, 16).ok()?;
                                if (0xDC00..0xE000).contains(&lo) {
                                    self.i += 6;
                                    cp = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
                                }
                            }
                            char::from_u32(cp).unwrap_or('\u{FFFD}')
                        }
                        other => other as char,
                    };
                    let mut buf = [0; 4];
                    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                }
                c => out.push(c),
            }
        }
    }

    fn value(&mut self) -> Option<Json> {
        if self.depth == MAX_DEPTH {
            return None;
        }
        self.depth += 1;
        let v = self.value_here();
        self.depth -= 1;
        v
    }

    fn value_here(&mut self) -> Option<Json> {
        self.ws();
        match *self.s.get(self.i)? {
            b'"' => self.string().map(Json::Str),
            b'{' => {
                self.i += 1;
                let mut members = Vec::new();
                if self.eat(b'}').is_some() {
                    return Some(Json::Obj(members));
                }
                loop {
                    let k = self.string()?;
                    self.eat(b':')?;
                    let v = self.value()?;
                    members.push((k, v));
                    if self.eat(b',').is_none() {
                        self.eat(b'}')?;
                        return Some(Json::Obj(members));
                    }
                }
            }
            b'[' => {
                self.i += 1;
                if self.eat(b']').is_some() {
                    return Some(Json::Other);
                }
                loop {
                    self.value()?;
                    if self.eat(b',').is_none() {
                        self.eat(b']')?;
                        return Some(Json::Other);
                    }
                }
            }
            _ => {
                let start = self.i;
                while self
                    .s
                    .get(self.i)
                    .is_some_and(|c| c.is_ascii_alphanumeric() || b"+-.".contains(c))
                {
                    self.i += 1;
                }
                (self.i > start).then_some(Json::Other)
            }
        }
    }
}

fn parse_json(text: &str) -> Option<Json> {
    let mut r = Reader {
        s: text.as_bytes(),
        i: 0,
        depth: 0,
    };
    let v = r.value()?;
    r.ws();
    (r.i == r.s.len()).then_some(v)
}

/// "Resolve a URL-like module specifier": absolute URLs and `/`, `./`,
/// `../` paths against `base`.
pub(crate) fn url_like(specifier: &str, base: &Url) -> Option<Url> {
    if specifier.starts_with('/') || specifier.starts_with("./") || specifier.starts_with("../") {
        return base.join(specifier).ok();
    }
    Url::parse(specifier).ok()
}

fn specifier_map(
    members: Vec<(String, Json)>,
    base: &Url,
    errors: &mut Vec<String>,
) -> SpecifierMap {
    let mut out: SpecifierMap = Vec::new();
    for (key, value) in members {
        if key.is_empty() {
            continue;
        }
        let key = url_like(&key, base).map_or(key, String::from);
        let url = match value {
            Json::Str(v) => match url_like(&v, base) {
                Some(u) if key.ends_with('/') && !u.as_str().ends_with('/') => {
                    errors.push(format!("Invalid address \"{v}\" for package specifier key \"{key}\". Package addresses must end with \"/\"."));
                    None
                }
                Some(u) => Some(u),
                None => {
                    errors.push(format!(
                        "Invalid address \"{v}\" for the specifier key \"{key}\"."
                    ));
                    None
                }
            },
            _ => {
                errors.push(format!(
                    "Invalid address for the specifier key \"{key}\". Addresses must be strings."
                ));
                None
            }
        };
        out.retain(|(k, _)| *k != key);
        out.push((key, url));
    }
    sort_desc(&mut out);
    out
}

fn sort_desc<T>(v: &mut [(String, T)]) {
    v.sort_by(|a, b| b.0.cmp(&a.0));
}

/// Look `normalized` up in `map` (exact or trailing-slash prefix match).
fn lookup(map: &SpecifierMap, normalized: &str) -> Option<Result<Url, ()>> {
    for (key, url) in map {
        if key == normalized {
            return Some(url.clone().ok_or(()));
        }
        if key.ends_with('/') && normalized.starts_with(key.as_str()) {
            let Some(prefix) = url else {
                return Some(Err(()));
            };
            let rest = &normalized[key.len()..];
            return Some(match prefix.join(rest) {
                Ok(u) if u.as_str().starts_with(prefix.as_str()) => Ok(u),
                _ => Err(()),
            });
        }
    }
    None
}

/// The entries of an `integrity` member: URLs and their metadata.
fn integrity_map(
    members: Vec<(String, Json)>,
    base: &Url,
    errors: &mut Vec<String>,
) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (key, value) in members {
        match (url_like(&key, base), value) {
            (Some(url), Json::Str(integrity)) => out.push((url.into(), integrity)),
            (None, _) => errors.push(format!(
                "Invalid URL \"{key}\" in the \"integrity\" member of the import map."
            )),
            _ => errors.push(format!(
                "Invalid integrity value for the specifier key \"{key}\". Integrity values must be strings."
            )),
        }
    }
    out
}

/// The `integrity` member of the import map `json`.
pub(crate) fn integrity_of(json: &str, base: &Url) -> Vec<(String, String)> {
    let Some(Json::Obj(top)) = parse_json(json) else {
        return Vec::new();
    };
    top.into_iter()
        .filter(|(k, _)| k == "integrity")
        .flat_map(|(_, v)| match v {
            Json::Obj(m) => integrity_map(m, base, &mut Vec::new()),
            _ => Vec::new(),
        })
        .collect()
}

impl ImportMap {
    /// Parse `json` and merge it in (entries already present win). Returns
    /// the problems to report on the console.
    pub(crate) fn register(&mut self, json: &str, base: &Url) -> Vec<String> {
        let mut errors = Vec::new();
        let Some(Json::Obj(top)) = parse_json(json) else {
            errors.push("Failed to parse import map: invalid JSON or not an object.".to_owned());
            return errors;
        };
        let mut imports = Vec::new();
        let mut scopes = Vec::new();
        for (k, v) in top {
            match (k.as_str(), v) {
                ("imports", Json::Obj(m)) => imports = specifier_map(m, base, &mut errors),
                ("scopes", Json::Obj(m)) => {
                    for (prefix, v) in m {
                        let (Some(url), Json::Obj(map)) = (base.join(&prefix).ok(), v) else {
                            errors.push(format!("Invalid scope \"{prefix}\" in the import map."));
                            continue;
                        };
                        scopes.push((String::from(url), specifier_map(map, base, &mut errors)));
                    }
                }
                ("integrity", Json::Obj(m)) => {
                    for (url, integrity) in integrity_map(m, base, &mut errors) {
                        let map = Arc::make_mut(&mut self.integrity);
                        map.entry(url).or_insert(integrity);
                    }
                }
                ("imports" | "scopes" | "integrity", _) => {
                    errors.push(format!(
                        "Failed to parse import map: \"{k}\" must be a JSON object."
                    ));
                }
                _ => {}
            }
        }
        for (k, u) in imports {
            if !self.imports.iter().any(|(e, _)| *e == k) {
                self.imports.push((k, u));
            }
        }
        sort_desc(&mut self.imports);
        for (prefix, map) in scopes {
            match self.scopes.iter_mut().find(|(p, _)| *p == prefix) {
                Some((_, existing)) => {
                    for (k, u) in map {
                        if !existing.iter().any(|(e, _)| *e == k) {
                            existing.push((k, u));
                        }
                    }
                    sort_desc(existing);
                }
                None => self.scopes.push((prefix, map)),
            }
        }
        sort_desc(&mut self.scopes);
        errors
    }

    /// Resolve `specifier` imported from `base` (the importing script's
    /// URL). `None` = not resolvable (bare and unmapped, or blocked).
    pub(crate) fn resolve(&self, specifier: &str, base: &Url) -> Option<Url> {
        let as_url = url_like(specifier, base);
        let normalized = as_url.as_ref().map_or(specifier, Url::as_str);
        let mut base_str = base.as_str();
        if let Some(i) = base_str.find('#') {
            base_str = &base_str[..i];
        }
        for (prefix, map) in &self.scopes {
            if (prefix == base_str
                || (prefix.ends_with('/') && base_str.starts_with(prefix.as_str())))
                && let Some(r) = lookup(map, normalized)
            {
                return r.ok();
            }
        }
        if let Some(r) = lookup(&self.imports, normalized) {
            return r.ok();
        }
        as_url
    }
}

/// Fill the `import.meta` of `module`, which came from `url`. Its `resolve`
/// answers what an `import` in it would load, by the import map of `page`
/// (workers have none).
pub(crate) fn set_meta<'js>(
    module: &Module<'js, Declared>,
    url: &str,
    page: Weak<Shared>,
) -> rquickjs::Result<()> {
    let meta = module.meta()?;
    meta.set("url", url)?;
    let base = url.to_owned();
    let resolve = move |ctx: Ctx<'js>, specifier: Opt<Coerced<String>>| {
        let specifier = specifier.0.map_or_else(|| "undefined".to_owned(), |s| s.0);
        let found = Url::parse(&base)
            .ok()
            .and_then(|base| match page.upgrade() {
                Some(page) => page.import_map.borrow().resolve(&specifier, &base),
                None => url_like(&specifier, &base),
            });
        found.map(String::from).ok_or_else(|| {
            Exception::throw_type(
                &ctx,
                &format!(
                    "Failed to resolve module specifier {specifier}: Relative references must start with either \"/\", \"./\", or \"../\"."
                ),
            )
        })
    };
    let resolve = Function::new(meta.ctx().clone(), resolve)?
        .with_name("resolve")?
        .with_length(1)?;
    meta.set("resolve", resolve)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_prefix_scope_and_merge_resolution() {
        let base = Url::parse("https://a.test/app/index.html").unwrap();
        let mut m = ImportMap::default();
        let errs = m.register(
            r#"{"imports":{"react":"/vendor/react.js","lib/":"./lib/","bad":1},
               "scopes":{"/app/admin/":{"react":"https://cdn.test/react-admin.js"}}}"#,
            &base,
        );
        assert_eq!(errs.len(), 1);
        macro_rules! r {
            ($s:expr, $from:expr) => {
                m.resolve($s, &Url::parse($from).unwrap()).map(String::from)
            };
        }
        assert_eq!(
            r!("react", "https://a.test/app/main.js").as_deref(),
            Some("https://a.test/vendor/react.js")
        );
        assert_eq!(
            r!("lib/x/y.js", "https://a.test/").as_deref(),
            Some("https://a.test/app/lib/x/y.js")
        );
        assert_eq!(
            r!("react", "https://a.test/app/admin/p.js").as_deref(),
            Some("https://cdn.test/react-admin.js")
        );
        assert_eq!(r!("bad", "https://a.test/"), None);
        assert_eq!(r!("nope", "https://a.test/"), None);
        assert_eq!(
            r!("./z.js", "https://a.test/q/m.js").as_deref(),
            Some("https://a.test/q/z.js")
        );
        // A later map never overrides an existing entry.
        m.register(
            r#"{"imports":{"react":"/other.js","vue":"/vue.js"}}"#,
            &base,
        );
        assert_eq!(
            r!("react", "https://a.test/").as_deref(),
            Some("https://a.test/vendor/react.js")
        );
        assert_eq!(
            r!("vue", "https://a.test/").as_deref(),
            Some("https://a.test/vue.js")
        );
    }

    #[test]
    fn deep_maps_are_errors() {
        let base = Url::parse("https://a.test/").unwrap();
        for open in ["[", "{\"a\":"] {
            let json = format!("{{\"imports\":{}", open.repeat(200_000));
            assert_eq!(ImportMap::default().register(&json, &base).len(), 1);
        }
    }
}
