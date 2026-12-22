//! XML documents, namespaced nodes, `XMLSerializer` and XPath. The expected
//! values are Chromium's (`tests/interfaces/{xml,xpath}.js` compare more).

mod support;

use support::*;

fn check(f: &mut Fixture, cases: &[(&str, &str)]) {
    for (js, want) in cases {
        assert_eq!(f.eval(&format!("attempt(() => {js})")), *want, "{js}");
    }
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

fn page() -> Fixture {
    let mut f = fixture();
    f.run(
        r#"const attempt = f => { try { return String(f()); } catch (e) { return `${e.name}: ${e.message}`; } };
           const parse = (s, type = 'text/xml') => new DOMParser().parseFromString(s, type);
           const text = n => new XMLSerializer().serializeToString(n);
           const trip = (s, type) => text(parse(s, type));
           // The reported errors, without the box around them.
           const errors = s => parse(s).getElementsByTagName('parsererror')[0]?.childNodes[1].textContent.trim() ?? 'none';"#,
    );
    f
}

#[test]
fn xml_round_trips() {
    let mut f = page();
    check(
        &mut f,
        &[
            (
                "trip('<a>&amp;&#65;&#x42;<![CDATA[x<y]]></a>')",
                "<a>&amp;AB<![CDATA[x<y]]></a>",
            ),
            (
                "trip('<?xml version=\"1.0\"?><?pi some data?><a/>')",
                "<?xml version=\"1.0\"?><?pi some data?><a/>",
            ),
            (
                "trip('<!DOCTYPE a [<!ENTITY e \"<b>1</b>\">]><a>&e;&e;</a>')",
                "<!DOCTYPE a><a><b>1</b><b>1</b></a>",
            ),
            (
                "trip('<!DOCTYPE html PUBLIC \"p\" \"s\"><html/>')",
                "<!DOCTYPE html PUBLIC \"p\" \"s\"><html/>",
            ),
            (
                "trip('<x:a xmlns:x=\"urn:x\" x:y=\"1\"><x:b/></x:a>')",
                "<x:a xmlns:x=\"urn:x\" x:y=\"1\"><x:b/></x:a>",
            ),
            (
                "trip('<a xmlns=\"urn:x\"><b xmlns=\"\"/><c/></a>')",
                "<a xmlns=\"urn:x\"><b xmlns=\"\"/><c/></a>",
            ),
            ("trip('<a\\n b=\"1\\t2\\n3\"/>')", "<a b=\"1 2 3\"/>"),
            ("trip('<a>1\\r\\n2\\r3</a>')", "<a>1\n2\n3</a>"),
            (
                "trip('<a b=\"&lt;&quot;&#10;&#9;\"/>')",
                "<a b=\"&lt;&quot;&#10;&#9;\"/>",
            ),
            (
                "trip('<html xmlns=\"http://www.w3.org/1999/xhtml\"><br/><div/></html>', 'application/xhtml+xml')",
                "<html xmlns=\"http://www.w3.org/1999/xhtml\"><br /><div></div></html>",
            ),
        ],
    );
}

#[test]
fn malformed_xml_reports_the_place() {
    let mut f = page();
    check(
        &mut f,
        &[
            ("errors('<a/>')", "none"),
            (
                "errors('')",
                "error on line 1 at column 1: Document is empty",
            ),
            (
                "errors('<a><b></a>')",
                "error on line 1 at column 11: Opening and ending tag mismatch: b line 1 and a",
            ),
            (
                "errors('<a>\\n<b>\\n</c></a>')",
                "error on line 3 at column 5: Opening and ending tag mismatch: b line 2 and c",
            ),
            (
                "errors('<a/><b/>')",
                "error on line 1 at column 5: Extra content at the end of the document",
            ),
            (
                "errors('<a>')",
                "error on line 1 at column 4: Premature end of data in tag a line 1",
            ),
            (
                "errors('<a>\u{e9}&nbsp;</a>')",
                "error on line 1 at column 11: Entity 'nbsp' not defined",
            ),
            (
                "errors('<a b=c/>')",
                "error on line 1 at column 6: AttValue: \" or ' expected",
            ),
            (
                "errors('<a b=\"1\" b=\"2\"/>')",
                "error on line 1 at column 15: Attribute b redefined",
            ),
            (
                "errors('<a>x]]>y</a>')",
                "error on line 1 at column 5: Sequence ']]>' not allowed in content",
            ),
            // Undeclared prefixes do not stop the parser.
            (
                "errors('<a><b:c/>\\n<d:e/></a>')",
                "error on line 1 at column 8: Namespace prefix b on c is not defined\nerror on line 2 at column 5: Namespace prefix d on e is not defined",
            ),
            // One that shares a line or a column with the last is dropped.
            (
                "errors('<a:b>\\n<c:d/> <e:f/></a:b>')",
                "error on line 1 at column 5: Namespace prefix a on b is not defined\nerror on line 2 at column 12: Namespace prefix e on f is not defined",
            ),
            // An entity that expands to itself, and one that grows without end.
            (
                "errors('<!DOCTYPE a [<!ENTITY e \"&e;\">]><a>&e;</a>')",
                "error on line 1 at column 4: Detected an entity reference loop",
            ),
            (
                "errors('<!DOCTYPE a [<!ENTITY a \"' + 'x'.repeat(1000) + '\">' + 'bcdefgh'.replace(/./g, c => `<!ENTITY ${c} \"${`&${String.fromCharCode(c.charCodeAt(0) - 1)};`.repeat(10)}\">`) + ']><a>&h;</a>').replace(/^.*: /, '')",
                "Detected an entity reference loop",
            ),
        ],
    );
}

#[test]
fn namespaced_nodes() {
    let mut f = page();
    f.run(
        r#"const d = parse('<r xmlns:m="urn:m"><m:t m:u="1" v="2">x</m:t><T/><t/></r>');
           const e = d.documentElement.firstChild;
           const html = document.createElement('p');"#,
    );
    check(
        &mut f,
        &[
            (
                "[d, e].map(n => Object.prototype.toString.call(n)).concat(d.constructor.name, d.contentType, d.nodeType)",
                "[object XMLDocument],[object Element],XMLDocument,text/xml,9",
            ),
            (
                "[e.nodeName, e.localName, e.prefix, e.namespaceURI]",
                "m:t,t,m,urn:m",
            ),
            (
                "[e.getAttributeNS('urn:m', 'u'), e.getAttributeNS(null, 'v'), e.getAttributeNS('urn:m', 'v'), e.getAttribute('m:u')]",
                "1,2,,1",
            ),
            (
                "[e.attributes[0].localName, e.attributes[0].prefix, e.attributes[0].namespaceURI, e.attributes[1].namespaceURI]",
                "u,m,urn:m,",
            ),
            (
                "[d.getElementsByTagName('t').length, d.getElementsByTagName('m:t').length, d.getElementsByTagNameNS('urn:m', 't').length, d.getElementsByTagNameNS('*', 't').length, d.getElementsByTagNameNS(null, 't').length]",
                "1,1,1,2,1",
            ),
            (
                "[e.lookupNamespaceURI('m'), e.lookupPrefix('urn:m'), e.lookupNamespaceURI(null), e.isDefaultNamespace(null)]",
                "urn:m,m,,true",
            ),
            (
                "document.createElementNS('urn:x', 'Foo') instanceof HTMLElement",
                "false",
            ),
            (
                "[document.createElementNS('urn:x', 'Foo').constructor === Element, document.createElement('foo').constructor.name]",
                "true,HTMLUnknownElement",
            ),
            (
                "document.createElementNS('', 'a:b')",
                "NamespaceError: Failed to execute 'createElementNS' on 'Document': The namespace URI provided ('') is not valid for the qualified name provided ('a:b').",
            ),
            (
                "html.setAttributeNS(null, 'a:b', '1')",
                "NamespaceError: Failed to execute 'setAttributeNS' on 'Element': '' is an invalid namespace for attributes.",
            ),
            // The namespace and local name decide which attribute is meant.
            (
                "{ const u = document.createElementNS('http://www.w3.org/2000/svg', 'use'); const X = 'http://www.w3.org/1999/xlink'; u.setAttributeNS(X, 'xlink:href', '#a'); u.setAttributeNS(X, 'href', '#b'); return [u.attributes.length, u.getAttribute('xlink:href'), u.getAttributeNS(X, 'href'), u.removeAttributeNS(X, 'href'), u.attributes.length]; }",
                "1,#b,#b,,0",
            ),
            (
                "text(document.createElementNS('http://www.w3.org/2000/svg', 'svg'))",
                "<svg xmlns=\"http://www.w3.org/2000/svg\"/>",
            ),
            (
                "document.createCDATASection('x')",
                "NotSupportedError: Failed to execute 'createCDATASection' on 'Document': This operation is not supported for HTML documents.",
            ),
            (
                "{ const c = d.createCDATASection('a'); return [c.nodeType, c.nodeName, c.data, c instanceof Text]; }",
                "4,#cdata-section,a,true",
            ),
            (
                "{ const p = d.createProcessingInstruction('a', 'b'); p.data = 'c'; return [p.nodeType, p.target, p.nodeValue, text(p)]; }",
                "7,a,c,<?a c?>",
            ),
            (
                "{ const t = document.implementation.createDocumentType('q', 'pub', 'sys'); return text(document.implementation.createDocument('urn:a', 'p:q', t)); }",
                "<!DOCTYPE q PUBLIC \"pub\" \"sys\"><p:q xmlns:p=\"urn:a\"/>",
            ),
            (
                "{ d.documentElement.innerHTML = '<a>1</a><b/>'; return text(d); }",
                "<r xmlns:m=\"urn:m\"><a>1</a><b/></r>",
            ),
            (
                "{ d.documentElement.innerHTML = '<a>'; }",
                "SyntaxError: Failed to set the 'innerHTML' property on 'Element': The provided markup is invalid XML, and therefore cannot be inserted into an XML document.",
            ),
            ("d.documentElement.innerHTML", "<a>1</a><b/>"),
            (
                "{ const c = d.cloneNode(true); return [c instanceof XMLDocument, c !== d, text(c) === text(d)]; }",
                "true,true,true",
            ),
        ],
    );
}

/// The document of a node outlives its first wrapper.
#[test]
fn a_node_keeps_its_xml_document() {
    let mut f = page();
    f.run("var kept = parse('<r a=\"1\"/>').documentElement; for (let i = 0; i < 5000; i++) document.createElement('i');");
    f.ctx.collect_garbage();
    check(
        &mut f,
        &[(
            "[kept.ownerDocument instanceof XMLDocument, kept.ownerDocument.contentType, kept.ownerDocument.createElement('Q').nodeName, kept.parentNode === kept.ownerDocument]",
            "true,text/xml,Q,true",
        )],
    );
}

#[test]
fn xpath_values_and_conversions() {
    let mut f = page();
    f.run("const x = (e, type = 0) => { const r = document.evaluate(e, document, null, type); return [r.resultType, r.resultType === 1 ? r.numberValue : r.resultType === 2 ? r.stringValue : r.booleanValue].join(':'); };");
    check(
        &mut f,
        &[
            ("x('1+2*3 - 4 div 2')", "1:5"),
            ("x('-5 mod 2')", "1:-1"),
            ("x('string(1 div 3)')", "2:0.333333"),
            ("x('string(123456789.123)')", "2:1.23457e+8"),
            ("x('number(\"1e3\")')", "1:NaN"),
            ("x('substring(\"12345\", 1.5, 2.6)')", "2:234"),
            ("x('substring(\"12345\", 0 div 0, 3)')", "2:"),
            ("x('translate(\"bar\", \"abc\", \"AB\")')", "2:BAr"),
            ("x('normalize-space(\"  a  b \")')", "2:a b"),
            ("x('round(-1.5)')", "1:-1"),
            ("x('true() = \"a\"')", "3:true"),
            ("x('\"a\" < \"b\"')", "3:false"),
            ("x('count(//p)', 2)", "2:1"),
            ("x('//zz', 3)", "3:false"),
            (
                "x('\"a\"', 7)",
                "TypeError: Failed to execute 'evaluate' on 'Document': The result is not a node set, and therefore cannot be converted to the desired type.",
            ),
            (
                "x('count(1)')",
                "SyntaxError: Failed to execute 'evaluate' on 'Document': Type conversion failed while evaluating the expression.",
            ),
            (
                "x('//li[')",
                "SyntaxError: Failed to execute 'evaluate' on 'Document': The string '//li[' is not a valid XPath expression.",
            ),
            (
                "x('foo()')",
                "SyntaxError: Failed to execute 'evaluate' on 'Document': The string 'foo()' is not a valid XPath expression.",
            ),
            (
                "x('x:y')",
                "NamespaceError: Failed to execute 'evaluate' on 'Document': The string 'x:y' contains unresolvable namespaces.",
            ),
        ],
    );
}

#[test]
fn xpath_selects_nodes() {
    let mut f = page();
    f.run(
        r#"document.getElementById('a').innerHTML = '<ul id="l"><li>one</li><li class="on">two</li><li>three</li></ul><p>x <b>y</b></p>';
           const show = n => n === null ? null : n.nodeType === 2 ? `@${n.name}=${n.value}` : n.nodeType === 1 ? n.localName + (n.localName === 'li' ? `(${n.textContent})` : '') : n.nodeName;
           const all = (e, node = document, resolver = null) => { const r = (node.nodeType === 9 ? node : node.ownerDocument).evaluate(e, node, resolver, 7), out = []; for (let i = 0; i < r.snapshotLength; i++) out.push(show(r.snapshotItem(i))); return out; };
           const on = document.evaluate('//li[@class]', document, null, 9).singleNodeValue;
           const xml = parse('<?p d?><r xmlns="urn:d" xmlns:m="urn:m" xml:lang="en-US"><m:a m:k="1" k="2">x<![CDATA[y]]></m:a><b xml:lang="de"/><B xmlns=""/></r>');
           const ns = p => ({ m: 'urn:m', d: 'urn:d' })[p] ?? null;"#,
    );
    check(
        &mut f,
        &[
            ("all('//li')", "li(one),li(two),li(three)"),
            ("all('//LI[last()]')", "li(three)"),
            ("all('//li[position() mod 2 = 1]')", "li(one),li(three)"),
            ("all('//p | //ul')", "ul,p"),
            (
                "all('//li[. = \"two\"]/following-sibling::*[1]')",
                "li(three)",
            ),
            ("all('id(\"l\")/li[2]/@class')", "@class=on"),
            ("all('preceding-sibling::li', on)", "li(one)"),
            ("all('ancestor::*[1]', on)", "ul"),
            (
                "all('string(.)', on)",
                "TypeError: Failed to execute 'evaluate' on 'Document': The result is not a node set, and therefore cannot be converted to the desired type.",
            ),
            ("all('.//text()', on)", "#text"),
            ("all('..', on.getAttributeNode('class'))", "li(two)"),
            // Unprefixed names mean HTML elements in HTML documents, and
            // elements without a namespace in XML ones.
            ("all('//b', xml)", ""),
            ("all('//B', xml)", "B"),
            ("all('//d:b', xml, ns)", "b"),
            (
                "all('//m:*/@m:k', xml, { lookupNamespaceURI: ns })",
                "@m:k=1",
            ),
            ("all('//@k', xml)", "@k=2"),
            ("all('//m:a/text()', xml, ns)", "#text,#cdata-section"),
            ("all('/processing-instruction(\"p\")', xml)", "p"),
            ("all('//*[lang(\"en\")]', xml)", "r,a,B"),
            // Reverse axes come in document order when ordered is asked for.
            (
                "{ const r = document.evaluate('ancestor::*', on, null, 5); return [r.iterateNext(), r.iterateNext()].map(show); }",
                "html,body",
            ),
            (
                "{ const r = document.evaluate('ancestor::*', on, null, 4); return show(r.iterateNext()); }",
                "ul",
            ),
        ],
    );
}

#[test]
fn xpath_results_guard_their_type_and_document() {
    let mut f = page();
    f.run("const r = (type, e = '//p') => document.evaluate(e, document, null, type);");
    check(
        &mut f,
        &[
            (
                "r(7).numberValue",
                "TypeError: Failed to read the 'numberValue' property from 'XPathResult': The result type is not a number.",
            ),
            (
                "r(4).snapshotItem(0)",
                "TypeError: Failed to execute 'snapshotItem' on 'XPathResult': The result type is not a snapshot.",
            ),
            ("r(7).snapshotItem(9)", "null"),
            (
                "{ const i = r(4); document.body.append('x'); return [i.invalidIteratorState, attempt(() => i.iterateNext())]; }",
                "true,InvalidStateError: Failed to execute 'iterateNext' on 'XPathResult': The document has mutated since the result was returned.",
            ),
            // A snapshot stays readable and keeps removed nodes.
            (
                "{ const s = r(7), p = s.snapshotItem(0); p.remove(); return [s.snapshotLength, s.snapshotItem(0) === p]; }",
                "1,true",
            ),
            (
                "document.evaluate('1', null)",
                "TypeError: Failed to execute 'evaluate' on 'Document': parameter 2 is not of type 'Node'.",
            ),
            (
                "document.evaluate('.', document.createDocumentFragment())",
                "NotSupportedError: Failed to execute 'evaluate' on 'Document': The node provided is '#document-fragment', which is not a valid context node type.",
            ),
            (
                "{ const e = new XPathEvaluator().createExpression('count(//div)'); return [e.evaluate(document).numberValue, e.evaluate(document, 2).stringValue]; }",
                "1,1",
            ),
        ],
    );
}

/// Check `cases` in a page of their own; each took many minutes while the
/// parser or the serializer was quadratic.
fn check_hostile(cases: &'static [(&str, &str)]) {
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(move || {
            check(&mut page(), cases);
            done.send(())
        })
        .expect("thread");
    let limit = std::time::Duration::from_secs(120);
    finished
        .recv_timeout(limit)
        .expect("a case failed or hangs");
}

#[test]
fn lines_are_counted_once() {
    check_hostile(&[(
        "errors('<r>\\n' + '<a/>\\n'.repeat(200000) + ' <b>\\n</r>')",
        "error on line 200003 at column 5: Opening and ending tag mismatch: b line 200002 and r",
    )]);
}

#[test]
fn many_declarations_parse_in_linear_time() {
    check_hostile(&[
        (
            "{ let s = '<r'; for (let i = 0; i < 40000; i++) s += ` xmlns:p${i}='u${i}' a${i}=''`; return parse(s + '>' + '<a/>'.repeat(100000) + '<p1:b/></r>').documentElement.lastChild.namespaceURI; }",
            "u1",
        ),
        (
            "{ let s = '<r>'; for (let i = 0; i < 60000; i++) s += `<a xmlns='u${i}'/>`; return parse(s + \"<b xmlns='u59999'/>\".repeat(60000) + '</r>').documentElement.lastChild.namespaceURI; }",
            "u59999",
        ),
    ]);
}

#[test]
fn many_declarations_serialize_in_linear_time() {
    check_hostile(&[(
        "{ let s = '<r'; for (let i = 0; i < 50000; i++) s += ` xmlns:p${i}='u'`; s += '>' + \"<a xmlns:q='v'/>\".repeat(50000) + '</r>'; return trip(s) === s.replaceAll(\"'\", '\"'); }",
        "true",
    )]);
}

/// The places are Chromium's.
#[test]
fn nesting_is_limited() {
    let mut f = page();
    check(
        &mut f,
        &[
            ("errors('<a>'.repeat(5000) + '</a>'.repeat(5000))", "none"),
            (
                "errors('<a>'.repeat(100000))",
                "error on line 1 at column 15003: Excessive node nesting.",
            ),
            (
                "errors('<a>'.repeat(5000) + '\\n<b x=\"1\"  >' + '</b>' + '</a>'.repeat(5000))",
                "error on line 2 at column 11: Excessive node nesting.",
            ),
            (
                "parse('<a>'.repeat(5000) + '<b/>').getElementsByTagName('b').length",
                "1",
            ),
        ],
    );
}
