//! Natives of the `xml` chunk (`interfaces.js`): XML documents, namespaced
//! nodes and XPath over the document arena.

use std::rc::Rc;

use lumen_common::dom::xml::{XML_DOCUMENT, XmlNode, split_name};
use lumen_common::dom::xml_parse::{self, named_entity};
use lumen_common::dom::{Document, ElementData, NodeData, NodeId};
use rquickjs::{Array, Ctx, Exception, Function, IntoJs, Object, Result, Value};

use crate::natives::{Nullable, node};
use crate::shared::Shared;
use crate::xpath::{self, Evaluator, Item, NodeSet};
use crate::{xml, xpath::Value as XValue};

/// `XPathResult` types as numbers.
const NUMBER: u8 = 1;
const STRING: u8 = 2;
const BOOLEAN: u8 = 3;
const UNORDERED_ITERATOR: u8 = 4;

/// The set as `[id or [element id, attribute name], …]`.
fn items<'js>(ctx: &Ctx<'js>, doc: &Document, set: &[Item]) -> Result<Array<'js>> {
    let out = Array::new(ctx.clone())?;
    for (at, i) in set.iter().enumerate() {
        let id = i.node.index() as u32;
        let name = i
            .attr
            .and_then(|a| doc.element(i.node)?.attrs.get(a as usize));
        match name {
            Some(a) => {
                let pair = Array::new(ctx.clone())?;
                pair.set(0, id)?;
                pair.set(1, a.name.as_str())?;
                out.set(at, pair)?;
            }
            None => out.set(at, id)?,
        }
    }
    Ok(out)
}

/// `[type, value]` of an evaluation converted to result type `wanted`
/// (0: the expression's own); a string names the failure.
fn result<'js>(
    ctx: &Ctx<'js>,
    doc: &Document,
    ev: &Evaluator<'_>,
    context: Item,
    wanted: u8,
) -> Result<Value<'js>> {
    let Ok(value) = ev.evaluate(context) else {
        return "conversion".into_js(ctx);
    };
    let kind = match (&value, wanted) {
        (XValue::Number(_), 0) => NUMBER,
        (XValue::Text(_), 0) => STRING,
        (XValue::Bool(_), 0) => BOOLEAN,
        (XValue::Nodes(_), 0) => UNORDERED_ITERATOR,
        (_, k) => k,
    };
    let out = Array::new(ctx.clone())?;
    out.set(0, kind)?;
    match (kind, value) {
        (NUMBER, v) => out.set(1, ev.to_number(&v))?,
        (STRING, v) => out.set(1, ev.to_text(v))?,
        (BOOLEAN, v) => out.set(1, xpath::to_bool(&v))?,
        (_, XValue::Nodes(mut set)) => {
            // Ordered results; the single-node types only give the first.
            if matches!(kind, 5 | 7) {
                ev.sort(&mut set);
            }
            if matches!(kind, 8 | 9) {
                let first: Vec<Item> = ev.first(&set).into_iter().collect();
                out.set(1, items(ctx, doc, &first)?)?;
            } else {
                let NodeSet { items: list, .. } = &set;
                out.set(1, items(ctx, doc, list)?)?;
            }
        }
        _ => return "node set".into_js(ctx),
    }
    out.into_js(ctx)
}

pub(crate) fn install<'js>(ctx: &Ctx<'js>, s: &Rc<Shared>) -> Result<Object<'js>> {
    let o = crate::natives::private_object(ctx)?;
    macro_rules! def {
        ($name:literal, |$sh:ident, $ctx:ident $(, $arg:ident : $ty:ty)*| -> $ret:ty $body:block) => {{
            let $sh = s.clone();
            o.set($name, Function::new(ctx.clone(), move |$ctx: Ctx<'js> $(, $arg: $ty)*| -> $ret { $body })?)?;
        }};
    }

    // Parse a document into the marked fragment `raw`; true when a
    // `<parsererror>` had to be shown.
    def!("parse", |sh, ctx, raw: u32, src: String| -> Result<bool> {
        let html = sh.services.html.clone();
        let named = |name: &str| named_entity(&*html, name);
        sh.with_doc_mut(|d| {
            let root = node(&ctx, d, raw)?;
            let parsed = xml_parse::parse_document(d, root, &src, &named);
            if let Some(decl) = &parsed.declaration {
                d.set_attribute(root, XML_DOCUMENT, decl.as_str());
            }
            if !parsed.errors.is_empty() {
                xml_parse::show_errors(d, root, &parsed.errors);
            }
            Ok(!parsed.errors.is_empty())
        })
    });
    def!("declaration", |sh, ctx, raw: u32| -> Result<String> {
        sh.with_doc(|d| {
            let id = node(&ctx, d, raw)?;
            if id == NodeId::ROOT {
                return Ok(d.xml_declaration().to_owned());
            }
            let e = d.element(id);
            Ok(e.and_then(|e| e.attr(XML_DOCUMENT))
                .unwrap_or("")
                .to_owned())
        })
    });
    def!("serialize", |sh, ctx, raw: u32| -> Result<String> {
        sh.with_doc(|d| Ok(xml::serialize(d, node(&ctx, d, raw)?, true)))
    });
    // An element with a namespace (`uri`, `""` = none) and maybe a prefix;
    // the caller validated the name.
    def!("element", |sh,
                     ctx,
                     uri: String,
                     qname: String,
                     whole: rquickjs::function::Opt<bool>|
     -> Result<u32> {
        sh.with_doc_mut(|d| {
            let (prefix, local) = match whole.0 {
                Some(true) => (None, qname.as_str()),
                _ => split_name(&qname),
            };
            let Some(namespace) = d.intern_namespace(&uri) else {
                return Err(Exception::throw_range(
                    &ctx,
                    "Too many namespaces in this document.",
                ));
            };
            let id = d.create_node(NodeData::Element(ElementData {
                namespace,
                ..ElementData::new(local, Vec::new())
            }));
            if let Some(p) = prefix {
                d.set_xml_node(id, XmlNode::Prefix(p.into()));
            }
            Ok(id.index() as u32)
        })
    });
    def!("cdata", |sh, _ctx, text: String| -> u32 {
        sh.with_doc_mut(|d| {
            let id = d.create_text(text);
            d.set_xml_node(id, XmlNode::Cdata);
            id.index() as u32
        })
    });
    def!("instruction", |sh,
                         _ctx,
                         target: String,
                         data: String|
     -> u32 {
        sh.with_doc_mut(|d| {
            let id = d.create_node(NodeData::Comment(data));
            d.set_xml_node(
                id,
                XmlNode::Instruction {
                    target: target.into(),
                },
            );
            id.index() as u32
        })
    });
    def!("doctype", |sh,
                     _ctx,
                     name: String,
                     public_id: String,
                     system_id: String|
     -> u32 {
        sh.with_doc_mut(|d| {
            let id = d.create_node(NodeData::Doctype { name });
            d.set_xml_node(
                id,
                XmlNode::Doctype {
                    public_id: public_id.into(),
                    system_id: system_id.into(),
                },
            );
            id.index() as u32
        })
    });
    // `DocumentType.publicId` / `systemId`.
    def!("doctypeIds", |sh, ctx, raw: u32| -> Result<Vec<String>> {
        sh.with_doc(|d| {
            Ok(match d.xml_node(node(&ctx, d, raw)?) {
                Some(XmlNode::Doctype {
                    public_id,
                    system_id,
                }) => {
                    vec![public_id.to_string(), system_id.to_string()]
                }
                _ => vec![String::new(), String::new()],
            })
        })
    });
    def!("attributeNamespace", |sh,
                                ctx,
                                raw: u32,
                                name: String|
     -> Result<String> {
        sh.with_doc(|d| Ok(d.attribute_namespace(node(&ctx, d, raw)?, &name).to_owned()))
    });
    // `Node.lookupNamespaceURI` / `lookupPrefix` from element `raw`.
    def!("namespace", |sh,
                       ctx,
                       raw: u32,
                       prefix: Option<String>|
     -> Result<Nullable<String>> {
        sh.with_doc(|d| {
            let id = node(&ctx, d, raw)?;
            Ok(Nullable(
                d.locate_namespace(id, prefix.as_deref()).map(str::to_owned),
            ))
        })
    });
    def!("prefixOf", |sh,
                      ctx,
                      raw: u32,
                      uri: String|
     -> Result<Nullable<String>> {
        sh.with_doc(|d| {
            let id = node(&ctx, d, raw)?;
            Ok(Nullable(d.locate_prefix(id, &uri).map(str::to_owned)))
        })
    });
    // Whether `name` can be a name in the DOM: 0 an element's, 1 an
    // attribute's, 2 a prefix, 3 a doctype's.
    def!("validName", |_sh, _ctx, name: String, what: u8| -> bool {
        let without = |more: &[u8]| {
            let bad = |c: u8| matches!(c, b'\0' | b'\t' | b'\n' | 0x0C | b'\r' | b' ' | b'>');
            !name.bytes().any(|c| bad(c) || more.contains(&c))
        };
        match what {
            0 => crate::natives::valid_element_name(&name),
            1 => crate::natives::valid_attribute_name(&name),
            2 => !name.is_empty() && without(b"/"),
            _ => without(b""),
        }
    });
    def!("isName", |_sh, _ctx, name: String| -> bool {
        name.starts_with(xml_parse::is_name_start) && name.chars().all(xml_parse::is_name_char)
    });
    // Compile an XPath expression: `null` (a syntax error) or
    // `[prefixes, evaluate(id, attribute | null, type, uris)]`.
    def!("xpath", |sh,
                   ctx,
                   src: String|
     -> Result<Nullable<Array<'js>>> {
        let Ok(expression) = xpath::compile(&src) else {
            return Ok(Nullable(None));
        };
        let out = Array::new(ctx.clone())?;
        out.set(0, expression.prefixes.clone())?;
        let sh = sh.clone();
        let run = move |ctx: Ctx<'js>,
                        raw: u32,
                        attr: Option<String>,
                        wanted: u8,
                        uris: Vec<String>|
              -> Result<Value<'js>> {
            sh.with_doc(|d| {
                let id = node(&ctx, d, raw)?;
                let index = attr.and_then(|name| {
                    let attrs = &d.element(id)?.attrs;
                    attrs.iter().position(|a| a.name == name).map(|i| i as u32)
                });
                let context = Item {
                    node: id,
                    attr: index,
                };
                let ev = Evaluator::new(d, &expression, &uris, context);
                result(&ctx, d, &ev, context, wanted)
            })
        };
        out.set(1, Function::new(ctx.clone(), run)?)?;
        Ok(Nullable(Some(out)))
    });
    Ok(o)
}
