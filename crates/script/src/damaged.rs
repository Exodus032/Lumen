//! What scripts hand to the engine's own readers, and the profile's files,
//! damaged.

use lumen_common::Url;
use lumen_common::dom::{Document, NodeId, xml_parse};
use lumen_damage::{Check, Meter};

use crate::importmap::ImportMap;
use crate::worker::WORKER_STACK_SIZE;
use crate::{base64, cache_store, codec, idb_store, storage, xpath};

#[global_allocator]
static METER: Meter = Meter;

/// QuickJS' stack limit in documents and workers is far below this.
const STACK: usize = WORKER_STACK_SIZE >> 10;

const XML: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<!DOCTYPE r [<!ENTITY a \"x&#65;\"><!ENTITY b '<i k=\"&a;\">&a;&a;</i>'>]>\n\
<r xmlns=\"urn:x\" xmlns:p='urn:p' p:q=\"1 &lt; 2\"><!-- c --><?go on?><p:e a='&b;'/>&b;<![CDATA[<raw>]]>t\u{e4}xt</r>";

fn document(text: &str) -> Document {
    let mut doc = Document::new(Url::parse("https://a.example/").expect("a URL"));
    xml_parse::parse_document(&mut doc, NodeId::ROOT, text, &|name| {
        (name == "nbsp").then(|| "\u{a0}".to_owned())
    });
    doc
}

/// `body` as a stored file: its magic and its checksum are right.
fn sealed(magic: &[u8; 8], body: &[u8]) -> Vec<u8> {
    let mut file = magic.to_vec();
    file.extend_from_slice(body);
    let sum = storage::fnv64(&file);
    file.extend_from_slice(&sum.to_le_bytes());
    file
}

fn read_json(text: &str) {
    let runtime = rquickjs::Runtime::new().expect("a runtime");
    runtime.set_max_stack_size(1 << 20);
    let context = rquickjs::Context::full(&runtime).expect("a context");
    context.with(|ctx| {
        if let Ok(value) = ctx.json_parse(text) {
            let _ = ctx.json_stringify(value);
        }
        ctx.catch();
    });
}

fn module(bytes: &[u8]) {
    let mut config = wasmi::Config::default();
    config.consume_fuel(true);
    config.set_max_recursion_depth(1024);
    let engine = wasmi::Engine::new(&config);
    if let Ok(module) = wasmi::Module::new(&engine, bytes) {
        module.imports().for_each(drop);
        module.exports().for_each(drop);
        module.custom_sections().for_each(drop);
    }
}

const WAT: &str = r#"(module (import "m" "f" (func $f (param i32) (result i32))) (memory (export "mem") 1 2)
    (table 2 funcref) (elem (i32.const 0) $g $f) (global $x (mut i64) (i64.const -5)) (data (i32.const 8) "abc")
    (func $g (export "g") (param i32 i64) (result i32) (local f64)
      (block $b (loop $l (br_if $b (i32.eqz (local.get 0))) (local.set 0 (call $f (local.get 0))) (br $l)))
      (global.set $x (i64.add (global.get $x) (local.get 1)))
      (br_table 0 0 (i32.load8_u offset=3 (local.get 0))) unreachable)
    (func (export "h") (result f32) (f32.demote_f64 (f64.sqrt (f64.const 2.5)))))"#;

lumen_damage::checks! {
    xml => Check::texts(&[XML])
        .words(&["<", "</", "/>", ">", "&", ";", "&b;", "xmlns:p=", "\"", "<!ENTITY ", "<![CDATA[", "]]>", "<!--", "-->", "&#x", "\r\n"])
        .stack(STACK)
        .memory(64)
        .quick(1500)
        .run_text(|text| {
            let mut doc = document(text);
            let root = doc.children(NodeId::ROOT).next().unwrap_or(NodeId::ROOT);
            xml_parse::parse_fragment(&mut doc, root, text, &|_| None);
        });
    xpath => Check::texts(&[
            "//p:e[@a='x' or position() < last()]/ancestor-or-self::*[2] | id('k')/..",
            "concat(substring-before(string(.), 'a'), translate('abc', 'b', '')) != -(count(//*) mod 3 div 2)",
            "/r/descendant::text()[contains(., \"t\")][not(self::node())]/following-sibling::processing-instruction('go')",
        ])
        .words(&["//", "*", "[", "]", "(", ")", "..", "::", "|", "and ", "div ", "following::", "1e", "'"])
        .stack(STACK)
        .memory(64)
        .time(2000)
        .quick(1000)
        .run_text({
            let doc = document(XML);
            move |text| {
                let Ok(expression) = xpath::compile(text) else { return };
                let uris = vec!["urn:p".to_owned(); expression.prefixes.len()];
                let context = xpath::Item::node(NodeId::ROOT);
                let evaluator = xpath::Evaluator::new(&doc, &expression, &uris, context);
                if let Ok(value) = evaluator.evaluate(context) {
                    evaluator.to_text(value);
                }
            }
        });
    import_maps => Check::texts(&[r#"{"imports":{"a":"/a.js","b/":"./b/","\u00e4\ud83d\ude00":null},"scopes":{"/s/":{"a":"https://b.example/a.js"}},"integrity":{"/a.js":"sha256-x"},"x":[1,-2.5e3,true]}"#])
        .words(&["{", "}", "[", "]", ",", ":", "\"", "\\u", "\"imports\":"])
        .stack(STACK)
        .memory(16)
        .quick(4000)
        .run_text(|text| {
            let base = Url::parse("https://a.example/x/").expect("a URL");
            let mut map = ImportMap::default();
            map.register(text, &base);
            map.resolve("a", &base);
        });
    json => Check::texts(&[r#"{"a":[1,-2.5e3,true,null,"\u00e4\ud83d\n"],"b":{"c":{}}}"#])
        .words(&["{", "}", "[", "]", ",", ":", "\"", "\\u", "1e999", "\"__proto__\":"])
        .stack(STACK)
        .memory(32)
        .quick(500)
        .run_text(read_json);
    base64 => Check::texts(&["aGVsbG8gd29ybGQ=", "QUJD REVG\n"])
        .memory(4)
        .quick(4000)
        .run_text(|text| {
            if let Some(bytes) = base64::decode(text) {
                assert_eq!(base64::decode(&base64::encode(&bytes)), Some(bytes));
            }
        });
    webassembly => Check::new([wat::parse_str(WAT).expect("a module")])
        .stack(STACK)
        .memory(64)
        .quick(1000)
        .run(module);
    compression_streams => Check::new(["deflate", "deflate-raw"].map(|format| {
            let mut encoder = codec::compressor(format).expect("a format");
            let mut out = encoder.write(&b"some text, some text ".repeat(20)).expect("bytes");
            out.extend(encoder.finish().expect("bytes"));
            out
        }))
        .memory(16)
        .quick(3000)
        .run(|data| {
            for format in ["deflate", "deflate-raw"] {
                let mut decoder = codec::decompressor(format).expect("a format");
                if data.chunks(100).all(|part| decoder.write(part).is_ok()) {
                    let _ = decoder.finish();
                }
            }
        });
    stored_areas => Check::new([storage::sample()])
        .memory(16)
        .quick(4000)
        .run(|data| storage::read(&sealed(storage::LS_MAGIC, data)));
    stored_caches => Check::new([cache_store::sample()])
        .memory(16)
        .quick(4000)
        .run(|data| cache_store::read(&sealed(cache_store::MAGIC, data)));
    stored_databases => Check::new([idb_store::sample()])
        .memory(16)
        .quick(4000)
        .run(idb_store::read);
}
