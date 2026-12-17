"""Tests for pyuppsala.etree (lxml.etree-compatible API).

The bulk are *differential* tests: the same operations run through both
``pyuppsala.etree`` and the real ``lxml.etree``, asserting matching results.
These are skipped if lxml is not installed. A second group of standalone tests
covers pyuppsala-specific behavior (security limits, unsupported parser
options, exception identity) that should not depend on lxml.
"""

import io
import os
import sys

import pytest

import pyuppsala
from pyuppsala import etree as P

# lxml is only needed by the differential tests. Import it optionally so the
# standalone tests (TestStandalone) still run in environments without lxml.
try:
    import lxml.etree as L

    HAS_LXML = True
except ImportError:  # pragma: no cover - depends on the environment
    L = None
    HAS_LXML = False

requires_lxml = pytest.mark.skipif(not HAS_LXML, reason="lxml is not installed")


# ---------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------

SAMPLE = (
    "<root id='r'>"
    "head"
    "<child k='1'>one</child>tail1"
    "<child k='2'>two</child>tail2"
    "<other><deep>D</deep></other>"
    "<!--c-->"
    "</root>"
)

NS_DOC = (
    "<a:root xmlns:a='http://a' xmlns:b='http://b'>"
    "<a:item>x</a:item>"
    "<b:item>y</b:item>"
    "</a:root>"
)


def sibling_xml(count):
    """Build a wide tree that forces broad XPath traversal."""
    return "<r>" + "<a/>" * count + "</r>"


def lxml_canon(xml_text):
    """Reparse a serialized string with lxml and re-serialize, to neutralize
    formatting differences (self-closing tags, etc.) while checking semantics."""
    return L.tostring(L.fromstring(xml_text))


def walk_compare(pe, le):
    """Recursively assert two element trees agree on tag/text/tail/attrib."""
    if not isinstance(pe.tag, str) or not isinstance(le.tag, str):
        # Comment / PI node: compare by callable kind + text content.
        assert callable(pe.tag) and callable(le.tag), (pe.tag, le.tag)
        assert (pe.text or None) == (le.text or None), (pe.text, le.text)
        assert (pe.tail or None) == (le.tail or None), (pe.tail, le.tail)
        return
    assert pe.tag == le.tag, (pe.tag, le.tag)
    assert (pe.text or None) == (le.text or None), (pe.tag, pe.text, le.text)
    assert (pe.tail or None) == (le.tail or None), (pe.tag, pe.tail, le.tail)
    assert dict(pe.attrib) == dict(le.attrib), (pe.tag, dict(pe.attrib), dict(le.attrib))
    pkids = list(pe)
    lkids = list(le)
    assert len(pkids) == len(lkids), (pe.tag, len(pkids), len(lkids))
    for pc, lc in zip(pkids, lkids):
        walk_compare(pc, lc)


# ---------------------------------------------------------------------------
# Differential: parsing & navigation
# ---------------------------------------------------------------------------


@requires_lxml
class TestParseDifferential:
    def test_full_tree_walk(self):
        walk_compare(P.fromstring(SAMPLE), L.fromstring(SAMPLE))

    def test_namespaced_tree_walk(self):
        walk_compare(P.fromstring(NS_DOC), L.fromstring(NS_DOC))

    def test_tag_text_tail(self):
        pr, lr = P.fromstring(SAMPLE), L.fromstring(SAMPLE)
        assert pr.tag == lr.tag == "root"
        assert pr.text == lr.text == "head"
        assert pr[0].text == lr[0].text == "one"
        assert pr[0].tail == lr[0].tail == "tail1"

    def test_len_and_index(self):
        pr, lr = P.fromstring(SAMPLE), L.fromstring(SAMPLE)
        assert len(pr) == len(lr)
        assert pr.index(pr[1]) == lr.index(lr[1])

    def test_getparent_getnext_getprevious(self):
        pr, lr = P.fromstring(SAMPLE), L.fromstring(SAMPLE)
        assert pr[1].getparent().tag == lr[1].getparent().tag
        assert pr[0].getnext().tag == lr[0].getnext().tag
        assert pr[1].getprevious().tag == lr[1].getprevious().tag
        assert pr.getparent() is None and lr.getparent() is None


# ---------------------------------------------------------------------------
# Differential: search
# ---------------------------------------------------------------------------


@requires_lxml
class TestSearchDifferential:
    @pytest.mark.parametrize(
        "path",
        [
            "child",
            "other/deep",
            ".//deep",
            "child[@k='2']",
            "*",
            "child[2]",
            ".//child",
        ],
    )
    def test_findall(self, path):
        pr, lr = P.fromstring(SAMPLE), L.fromstring(SAMPLE)
        assert [e.tag for e in pr.findall(path)] == [e.tag for e in lr.findall(path)]

    def test_findtext(self):
        pr, lr = P.fromstring(SAMPLE), L.fromstring(SAMPLE)
        assert pr.findtext("child") == lr.findtext("child")
        assert pr.findtext("nope", "def") == lr.findtext("nope", "def")

    def test_find_namespaced(self):
        ns = {"a": "http://a", "b": "http://b"}
        pr, lr = P.fromstring(NS_DOC), L.fromstring(NS_DOC)
        assert pr.find("a:item", ns).text == lr.find("a:item", ns).text
        assert [e.tag for e in pr.findall("b:item", ns)] == [
            e.tag for e in lr.findall("b:item", ns)
        ]

    @pytest.mark.parametrize(
        "path",
        [
            "*",
            ".//*",
            "*[1]",
            "*[2]",
            "*[last()]",
            "a[@k='2']",
            ".//a",
            "b/a",
            # Namespaced descendant wildcards go through the _is_wildcard_tag
            # branch and must also exclude comments/PIs.
            ".//{*}*",
            ".//{*}*[1]",
            ".//{*}a",
        ],
    )
    def test_wildcards_with_comments(self, path):
        # Comments/PIs are children in our tree (like lxml) but must be excluded
        # from `*`/`//*` and never reach positional predicates -- verify the
        # stdlib ElementPath delegation matches lxml on a comment-bearing doc.
        doc = "<r><a k='1'/>t<!--c--><a k='2'/><b><a/></b></r>"

        def names(els):
            return ["#" if not isinstance(e.tag, str) else e.tag for e in els]

        assert names(P.fromstring(doc).findall(path)) == names(
            L.fromstring(doc).findall(path)
        )

    def test_iter(self):
        pr, lr = P.fromstring(SAMPLE), L.fromstring(SAMPLE)
        assert [e.tag for e in pr.iter("child")] == [e.tag for e in lr.iter("child")]

    def test_iter_wildcard_vs_none(self):
        # iter("*") is an element-only wildcard; iter() yields comments/PIs too.
        doc = "<r><a/><!--c--><?pi x?><b/></r>"
        pr, lr = P.fromstring(doc), L.fromstring(doc)

        def names(it):
            return ["#" if not isinstance(e.tag, str) else e.tag for e in it]

        assert names(pr.iter("*")) == names(lr.iter("*"))
        assert names(pr.iter()) == names(lr.iter())

    def test_child_iteration_lazy_matches_lxml(self):
        # __iter__ is a lazy native child iterator; behavior must match
        # lxml's equally-lazy ElementChildIterator.
        doc = "<r>t<a/><!--c-->x<?pi d?><b/>tail</r>"
        pr, lr = P.fromstring(doc), L.fromstring(doc)

        def names(it):
            return ["#" if not isinstance(c.tag, str) else c.tag for c in it]

        assert names(pr) == names(lr)  # elements, comments, PIs in order
        assert next(iter(pr)).tag == next(iter(lr)).tag  # early termination
        assert names(iter(P.fromstring("<r>text only</r>"))) == []
        # Live-chain semantics: a child appended mid-iteration is reached by
        # the ongoing walk, and an exhausted iterator stays exhausted.
        pi, li = iter(pr), iter(lr)
        next(pi), next(li)
        P.SubElement(pr, "new"), L.SubElement(lr, "new")
        assert names(pi) == names(li)
        assert next(pi, None) is None and next(li, None) is None

    def test_xml_incompatible_strings_rejected(self):
        # lxml parity: strings with XML-illegal characters (NUL, C0 controls
        # other than tab/LF/CR, lone surrogates, U+FFFE/U+FFFF) raise
        # ValueError at every DOM entry point instead of being stored raw.
        # Regression for the dom_mutate_fuzzer round-trip crash: a namespace
        # URI containing U+0005 was stored raw, its deep copy sanitized to
        # U+FFFD, so a second set() declared a new prefix and serialization
        # emitted two attributes that collide as duplicates on reparse.
        cases = [
            ("attr ns", lambda E: E.fromstring("<a/>").set("{\x05Q}k", "v")),
            ("attr val", lambda E: E.fromstring("<a/>").set("k", "a\x00b")),
            ("text", lambda E: setattr(E.fromstring("<a/>"), "text", "x\x08")),
            ("tail", lambda E: setattr(E.fromstring("<a><b/></a>")[0], "tail", "\x0c")),
            ("tag ns", lambda E: E.Element("{\x1fu}t")),
            ("comment", lambda E: E.Comment("c\x01")),
            ("nsmap", lambda E: E.Element("t", nsmap={"p": "u\x02"})),
        ]
        for name, fn in cases:
            for mod in (P, L):
                with pytest.raises(ValueError):
                    fn(mod)
        # Tab / newline / carriage return are legal XML chars and must pass.
        e = P.fromstring("<a/>")
        e.set("k", "a\tb\nc\rd")
        e.text = "\t\n\r"
        assert P.fromstring(P.tostring(e)) is not None

    def test_itertext(self):
        pr, lr = P.fromstring(SAMPLE), L.fromstring(SAMPLE)
        assert list(pr.itertext()) == list(lr.itertext())

    def test_xpath(self):
        pr, lr = P.fromstring(SAMPLE), L.fromstring(SAMPLE)
        assert [e.tag for e in pr.xpath("//child")] == [
            e.tag for e in lr.xpath("//child")
        ]
        assert pr.xpath("count(//child)") == lr.xpath("count(//child)")


# ---------------------------------------------------------------------------
# Differential: attributes
# ---------------------------------------------------------------------------


@requires_lxml
class TestAttribDifferential:
    def test_get_keys_items(self):
        pr, lr = P.fromstring(SAMPLE), L.fromstring(SAMPLE)
        assert pr.get("id") == lr.get("id")
        assert pr[0].get("k") == lr[0].get("k")
        assert sorted(pr.keys()) == sorted(lr.keys())
        assert dict(pr.items()) == dict(lr.items())

    def test_set_and_serialize(self):
        pr, lr = P.fromstring("<a/>"), L.fromstring("<a/>")
        pr.set("x", "1")
        lr.set("x", "1")
        assert lxml_canon(P.tostring(pr, encoding="unicode")) == L.tostring(lr)

    def test_attrib_mapping(self):
        pr, lr = P.fromstring(SAMPLE), L.fromstring(SAMPLE)
        assert ("id" in pr.attrib) == ("id" in lr.attrib)
        assert pr.attrib["id"] == lr.attrib["id"]
        with pytest.raises(KeyError):
            pr.attrib["missing"]


# ---------------------------------------------------------------------------
# Differential: building & serialization
# ---------------------------------------------------------------------------


def build_tree(etree_mod):
    root = etree_mod.Element("root", {"v": "1"})
    a = etree_mod.SubElement(root, "a")
    a.text = "hello"
    a.tail = "after"
    b = etree_mod.SubElement(root, "b")
    b.set("flag", "yes")
    return root


@requires_lxml
class TestBuildDifferential:
    def test_build_roundtrip(self):
        pr = build_tree(P)
        lr = build_tree(L)
        assert lxml_canon(P.tostring(pr, encoding="unicode")) == L.tostring(lr)

    def test_namespaced_build(self):
        pr = P.Element("{http://n}top", nsmap={"p": "http://n"})
        P.SubElement(pr, "{http://n}kid").text = "v"
        lr = L.Element("{http://n}top", nsmap={"p": "http://n"})
        L.SubElement(lr, "{http://n}kid").text = "v"
        assert lxml_canon(P.tostring(pr, encoding="unicode")) == L.tostring(lr)

    def test_comment_in_tree(self):
        pr = build_tree(P)
        pr.append(P.Comment("note"))
        lr = build_tree(L)
        lr.append(L.Comment("note"))
        assert lxml_canon(P.tostring(pr, encoding="unicode")) == L.tostring(lr)

    def test_tostring_bytes_default(self):
        pr = build_tree(P)
        assert isinstance(P.tostring(pr), bytes)


# ---------------------------------------------------------------------------
# Differential: mutation
# ---------------------------------------------------------------------------


@requires_lxml
class TestMutationDifferential:
    def test_append_insert_remove(self):
        def run(m):
            r = m.Element("r")
            for name in ("a", "b", "c"):
                m.SubElement(r, name)
            r.insert(1, m.Element("x"))
            r.remove(r.find("b"))
            return [e.tag for e in r]

        assert run(P) == run(L)

    def test_replace(self):
        def run(m):
            r = m.fromstring("<r><a/><b/></r>")
            r.replace(r[0], m.Element("z"))
            return [e.tag for e in r]

        assert run(P) == run(L)

    def test_remove_drops_tail(self):
        def run(m):
            r = m.fromstring("<r><a/>tail<b/></r>")
            r.remove(r[0])
            return m.tostring(r, encoding="unicode")

        assert lxml_canon(run(P)) == lxml_canon(run(L))

    def test_cross_tree_move(self):
        def run(m):
            src = m.fromstring("<src><moved>M</moved>t</src>")
            dst = m.Element("dst")
            dst.append(src[0])
            return (
                m.tostring(dst, encoding="unicode"),
                m.tostring(src, encoding="unicode"),
            )

        pd, ps = run(P)
        ld, ls = run(L)
        assert lxml_canon(pd) == lxml_canon(ld)
        assert lxml_canon(ps) == lxml_canon(ls)

    def test_text_tail_mutation(self):
        def run(m):
            r = m.Element("r")
            a = m.SubElement(r, "a")
            a.text = "T"
            a.tail = "L"
            a.text = None
            return m.tostring(r, encoding="unicode")

        assert lxml_canon(run(P)) == lxml_canon(run(L))


# ---------------------------------------------------------------------------
# Differential: namespaces / QName
# ---------------------------------------------------------------------------


@requires_lxml
class TestNamespaceDifferential:
    def test_nsmap(self):
        pr, lr = P.fromstring(NS_DOC), L.fromstring(NS_DOC)
        assert pr.nsmap == lr.nsmap

    def test_clark_tag(self):
        pr, lr = P.fromstring(NS_DOC), L.fromstring(NS_DOC)
        assert pr[0].tag == lr[0].tag == "{http://a}item"

    def test_qname(self):
        assert str(P.QName("http://n", "x")) == str(L.QName("http://n", "x"))
        assert P.QName("{http://n}x").localname == L.QName("{http://n}x").localname


# ---------------------------------------------------------------------------
# Differential: ElementTree & validation
# ---------------------------------------------------------------------------


@requires_lxml
class TestElementTreeDifferential:
    def test_parse_file(self, tmp_path):
        f = tmp_path / "d.xml"
        f.write_text(SAMPLE)
        pt = P.parse(str(f))
        lt = L.parse(str(f))
        assert pt.getroot().tag == lt.getroot().tag
        assert [e.tag for e in pt.findall("child")] == [
            e.tag for e in lt.findall("child")
        ]

    def test_write(self, tmp_path):
        pr = build_tree(P)
        f = tmp_path / "o.xml"
        P.ElementTree(pr).write(str(f))
        assert lxml_canon(f.read_text()) == L.tostring(build_tree(L))

    def test_elementtree_uses_selected_root(self):
        # ElementTree(child) is a view rooted at that child, not at the outer
        # document element.  This matters for serialization and validation
        # because sibling data must not leak into operations on the subtree.
        pr = P.fromstring("<r><a><x/></a><b>secret</b></r>")
        lr = L.fromstring("<r><a><x/></a><b>secret</b></r>")

        pt = P.ElementTree(pr[0])
        lt = L.ElementTree(lr[0])

        assert pt.getroot() is pr[0]
        assert lt.getroot() is lr[0]
        assert pt.getroot().tag == lt.getroot().tag == "a"
        assert lxml_canon(P.tostring(pt, encoding="unicode")) == L.tostring(lt)
        assert pt.getpath(pr[0]) == lt.getpath(lr[0]) == "/r/a"
        assert pt.getpath(pr[0][0]) == lt.getpath(lr[0][0]) == "/a/x"


SCHEMA = (
    "<xs:schema xmlns:xs='http://www.w3.org/2001/XMLSchema'>"
    "<xs:element name='note' type='xs:string'/>"
    "</xs:schema>"
)


@requires_lxml
class TestSchemaDifferential:
    def test_valid(self):
        schema_p = P.XMLSchema(P.fromstring(SCHEMA))
        schema_l = L.XMLSchema(L.fromstring(SCHEMA))
        doc_p = P.fromstring("<note>hi</note>")
        doc_l = L.fromstring("<note>hi</note>")
        assert schema_p.validate(doc_p) == schema_l.validate(doc_l) is True

    def test_invalid(self):
        schema_p = P.XMLSchema(P.fromstring(SCHEMA))
        bad = P.fromstring("<wrong/>")
        assert schema_p.validate(bad) is False
        with pytest.raises(P.DocumentInvalid):
            schema_p.assertValid(bad)


class TestSchemaStandalone:
    """XMLSchema behaviors that do not require a reference lxml install."""

    ANYURI_SCHEMA = (
        "<xs:schema xmlns:xs='http://www.w3.org/2001/XMLSchema'>"
        "<xs:element name='u' type='xs:anyURI'/>"
        "</xs:schema>"
    )

    def test_lenient_accepts_anyuri_with_space(self):
        # anyURI with a space is invalid under strict XSD but accepted by
        # libxml2/lxml; lenient=True wires the native set_lenient toggle to match.
        doc = P.fromstring("<u>http://example.com/a b</u>")
        strict = P.XMLSchema(P.fromstring(self.ANYURI_SCHEMA))
        lenient = P.XMLSchema(P.fromstring(self.ANYURI_SCHEMA), lenient=True)
        assert strict.validate(doc) is False
        assert lenient.validate(doc) is True

    def test_documentinvalid_error_log_is_per_instance(self):
        # A class-level list would leak appends across instances.
        a = P.DocumentInvalid("a")
        b = P.DocumentInvalid("b")
        a.error_log.append("x")
        assert a.error_log == ["x"]
        assert b.error_log == []

    @pytest.mark.parametrize(
        "path_mode", ["implicit", "explicit", "bytes_file", "bytes_base"]
    )
    def test_file_schema_with_circular_imports(self, tmp_path, path_mode):
        a_path = tmp_path / "a.xsd"
        b_path = tmp_path / "b.xsd"
        a_path.write_text(
            """\
<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema"
           xmlns:a="urn:example:a"
           xmlns:b="urn:example:b"
           targetNamespace="urn:example:a"
           elementFormDefault="qualified">
  <xs:import namespace="urn:example:b" schemaLocation="b.xsd"/>
  <xs:attributeGroup name="idAttributes">
    <xs:attribute name="id" type="xs:ID" use="optional"/>
  </xs:attributeGroup>
  <xs:element name="root">
    <xs:complexType>
      <xs:sequence>
        <xs:element ref="b:child" minOccurs="0"/>
      </xs:sequence>
      <xs:attributeGroup ref="a:idAttributes"/>
    </xs:complexType>
  </xs:element>
</xs:schema>"""
        )
        b_path.write_text(
            """\
<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema"
           xmlns:a="urn:example:a"
           xmlns:b="urn:example:b"
           targetNamespace="urn:example:b"
           elementFormDefault="qualified">
  <xs:import namespace="urn:example:a" schemaLocation="a.xsd"/>
  <xs:element name="child" type="xs:string"/>
</xs:schema>"""
        )

        kwargs = {
            "implicit": {"file": a_path},
            "explicit": {"file": a_path, "base_path": tmp_path},
            "bytes_file": {"file": os.fsencode(a_path), "base_path": str(tmp_path)},
            "bytes_base": {"file": str(a_path), "base_path": os.fsencode(tmp_path)},
        }[path_mode]
        schema = P.XMLSchema(**kwargs)
        document = P.fromstring(
            '<a:root xmlns:a="urn:example:a" xmlns:b="urn:example:b" id="root-id">'
            "<b:child>value</b:child>"
            "</a:root>"
        )

        assert schema.validate(document) is True


@requires_lxml
class TestExtendedDifferential:
    def test_slicing(self):
        xml = "<r><a/><b/><c/><d/></r>"
        pr, lr = P.fromstring(xml), L.fromstring(xml)
        assert [e.tag for e in pr[1:3]] == [e.tag for e in lr[1:3]]

    def test_extend(self):
        def run(m):
            r = m.Element("r")
            r.extend([m.Element("x"), m.Element("y")])
            return [e.tag for e in r]

        assert run(P) == run(L)

    def test_del_slice(self):
        def run(m):
            r = m.fromstring("<r><a/><b/><c/></r>")
            del r[0:2]
            return [e.tag for e in r]

        assert run(P) == run(L)

    def _canon_setslice(self, xml, op):
        rp, rl = P.fromstring(xml), L.fromstring(xml.encode())
        op(P, rp)
        op(L, rl)
        return (
            L.canonicalize(P.tostring(rp, encoding="unicode")),
            L.canonicalize(L.tostring(rl).decode()),
        )

    def test_setslice_reorder_full(self):
        # ``el[:] = sorted(el, key=...)`` -- pyFF's sort pipe (in-place reorder).
        p, l = self._canon_setslice(
            '<r><c id="3"/><a id="1"/><b id="2"/></r>',
            lambda m, r: r.__setitem__(
                slice(None), sorted(list(r), key=lambda e: e.get("id"))
            ),
        )
        assert p == l

    def test_setslice_reorder_preserves_tails(self):
        p, l = self._canon_setslice(
            '<r>\n  <a id="2">A</a>\n  <b id="1">B</b>\n</r>',
            lambda m, r: r.__setitem__(
                slice(None), sorted(list(r), key=lambda e: e.get("id"))
            ),
        )
        assert p == l

    def test_setslice_partial_replace(self):
        def op(m, r):
            r[1:3] = [m.Element("x"), m.Element("y")]

        p, l = self._canon_setslice("<r><a/><b/><c/><d/></r>", op)
        assert p == l

    def test_setslice_shrink_and_grow(self):
        def shrink(m, r):
            r[0:3] = [m.Element("x")]

        def grow(m, r):
            r[1:2] = [m.Element("x"), m.Element("y"), m.Element("z")]

        assert self._canon_setslice("<r><a/><b/><c/><d/></r>", shrink)[0] == \
            self._canon_setslice("<r><a/><b/><c/><d/></r>", shrink)[1]
        assert self._canon_setslice("<r><a/><b/><c/></r>", grow)[0] == \
            self._canon_setslice("<r><a/><b/><c/></r>", grow)[1]

    def test_setslice_extended(self):
        def op(m, r):
            r[0:4:2] = [m.Element("x"), m.Element("y")]

        p, l = self._canon_setslice("<r><a/><b/><c/><d/></r>", op)
        assert p == l

    def test_setslice_extended_size_mismatch_raises(self):
        r = P.fromstring("<r><a/><b/><c/><d/></r>")
        with pytest.raises(ValueError):
            r[0:4:2] = [P.Element("x")]

    def test_setslice_foreign_elements_moved_in(self):
        def op(m, r):
            src = m.fromstring("<s><p/><q/></s>")
            r[:] = list(src)

        p, l = self._canon_setslice("<r><a/></r>", op)
        assert p == l

    def test_processing_instruction(self):
        def run(m):
            r = m.Element("r")
            r.append(m.ProcessingInstruction("php", "echo 1"))
            return m.tostring(r, encoding="unicode")

        assert lxml_canon(run(P)) == lxml_canon(run(L))

    def test_addnext_addprevious(self):
        def run(m):
            r = m.fromstring("<r><a/></r>")
            r[0].addnext(m.Element("z"))
            r[0].addprevious(m.Element("y"))
            return [e.tag for e in r]

        assert run(P) == run(L) == ["y", "a", "z"]

    def test_fromstringlist(self):
        assert (
            P.fromstringlist(["<a>", "x", "</a>"]).text
            == L.fromstringlist(["<a>", "x", "</a>"]).text
        )

    def test_indent(self):
        def run(m):
            r = m.fromstring("<r><a><b>x</b></a></r>")
            m.indent(r)
            return m.tostring(r, encoding="unicode")

        assert run(P) == run(L)

    def test_tounicode(self):
        assert P.tounicode(P.fromstring("<a>1</a>")) == L.tostring(
            L.fromstring("<a>1</a>"), encoding="unicode"
        )

    def test_getpath(self):
        def run(m):
            r = m.fromstring("<r><a/><a/><b/></r>")
            return m.ElementTree(r).getpath(r[1])

        assert run(P) == run(L) == "/r/a[2]"


# ---------------------------------------------------------------------------
# Standalone (pyuppsala-specific, no lxml oracle)
# ---------------------------------------------------------------------------


class TestStandalone:
    def test_syntax_error_is_lxml_named(self):
        with pytest.raises(P.XMLSyntaxError):
            P.fromstring("<a></b>")

    def test_parse_error_alias(self):
        assert P.ParseError is P.XMLSyntaxError
        assert issubclass(P.XMLSyntaxError, P.LxmlError)

    def test_unsupported_parser_options_raise(self):
        for kwargs in (
            {"dtd_validation": True},
            {"load_dtd": True},
            {"resolve_entities": False},
        ):
            with pytest.raises(NotImplementedError):
                P.XMLParser(**kwargs)

    def test_recover_warns_and_is_ignored(self):
        # recover=True has no effect (uppsala parses strictly) but must not
        # hard-fail, so lxml code passing recover=True keeps running.
        with pytest.warns(UserWarning):
            parser = P.XMLParser(recover=True)
        # Well-formed input still parses; malformed input still raises.
        assert P.fromstring("<a><b/></a>", parser).tag == "a"
        with pytest.raises(P.XMLSyntaxError):
            P.fromstring("<a><b></a>", parser)

    def test_schema_assert_raises_assertionerror(self):
        # lxml parity: assert_() raises AssertionError, assertValid() raises
        # DocumentInvalid.
        schema = P.XMLSchema(P.fromstring(SCHEMA))
        schema.assert_(P.fromstring("<note>hi</note>"))  # valid: no raise
        bad = P.fromstring("<wrong/>")
        with pytest.raises(AssertionError):
            schema.assert_(bad)
        with pytest.raises(P.DocumentInvalid):
            schema.assertValid(bad)

    def test_cosmetic_parser_options_ignored(self):
        parser = P.XMLParser(collect_ids=False, compact=False, no_network=True)
        root = P.fromstring("<a><b/></a>", parser)
        assert root.tag == "a"

    def test_parser_rejects_unknown_kwargs(self):
        P.XMLParser(target=None, resolvers=None)
        with pytest.raises(TypeError):
            P.XMLParser(unexpected=True)

    def test_tag_getter_rejects_invalid_node(self):
        root = P.fromstring("<a/>")
        root._id = 10**9
        with pytest.raises(ValueError, match="Invalid node"):
            root.tag

    def test_remove_comments(self):
        parser = P.XMLParser(remove_comments=True)
        root = P.fromstring("<a><!--x--><b/></a>", parser)
        assert [e.tag for e in root] == ["b"]

    def test_strip_cdata_merges_surrounding_text(self):
        parser = P.XMLParser()
        root = P.fromstring("<a>t<![CDATA[u]]>v<b/>x<![CDATA[y]]>z</a>", parser)
        assert root.text == "tuv"
        assert root[0].tail == "xyz"
        assert P.tostring(root, encoding="unicode") == "<a>tuv<b/>xyz</a>"

    def test_strip_cdata_false_exposes_contiguous_text_and_tail(self):
        # With CDATA preservation, one logical lxml .text/.tail value can be
        # split across text + CDATA + text native nodes.  The public API should
        # expose and replace the whole contiguous run as one string.
        parser = P.XMLParser(strip_cdata=False)
        root = P.fromstring(
            "<a>t<![CDATA[u]]>v<b/>x<![CDATA[y]]>z<c/></a>",
            parser,
        )

        assert root.text == "tuv"
        assert root[0].tail == "xyz"

        root.text = "lead"
        root[0].tail = "tail"
        assert root.text == "lead"
        assert root[0].tail == "tail"
        assert (
            P.tostring(root, encoding="unicode")
            == "<a>lead<b/>tail<c/></a>"
        )

        root.text = None
        root[0].tail = None
        assert root.text is None
        assert root[0].tail is None
        assert P.tostring(root, encoding="unicode") == "<a><b/><c/></a>"

    def test_huge_tree_allows_deep_nesting(self):
        depth = 500
        xml = "<r>" + "<n>" * depth + "</n>" * depth + "</r>"
        with pytest.raises(P.XMLSyntaxError):
            P.fromstring(xml)  # default depth limit blocks it
        parser = P.XMLParser(huge_tree=True)
        root = P.fromstring(xml, parser)
        assert root.tag == "r"

    def test_forbid_dtd_parser_rejects_doctype(self):
        xml = '<!DOCTYPE r SYSTEM "r.dtd"><r/>'
        # Default parser accepts (DTD ignored); forbid_dtd rejects.
        assert P.fromstring(xml).tag == "r"
        parser = P.XMLParser(forbid_dtd=True)
        with pytest.raises(P.XMLSyntaxError):
            P.fromstring(xml, parser)

    def test_forbid_entities_parser_rejects_entity_decl(self):
        xml = '<!DOCTYPE r [ <!ENTITY x "y"> ]><r>&x;</r>'
        assert P.fromstring(xml).tag == "r"
        parser = P.XMLParser(forbid_entities=True)
        with pytest.raises(P.XMLSyntaxError):
            P.fromstring(xml, parser)

    def test_forbid_entities_allows_entity_free_dtd(self):
        # Narrower than forbid_dtd: an <!ELEMENT>-only DTD is still accepted.
        xml = "<!DOCTYPE r [ <!ELEMENT r EMPTY> ]><r/>"
        parser = P.XMLParser(forbid_entities=True)
        assert P.fromstring(xml, parser).tag == "r"

    def test_identity_stability(self):
        root = P.fromstring(SAMPLE)
        assert root[0] is root[0]
        assert root.find("child") is root[0]

    def test_iselement(self):
        root = P.fromstring("<a/>")
        assert P.iselement(root)
        assert not P.iselement("a")

    def test_fromstringlist_accepts_generator(self):
        # A generator (not a sequence) must work, not just lists.
        gen = (part for part in ("<a>", "x", "</a>"))
        root = P.fromstringlist(gen)
        assert root.tag == "a"
        assert root.text == "x"

    def test_fromstring_bom_prefixed_bytes(self):
        # In-memory parsing goes through fromstring; a UTF-8 BOM is handled.
        root = P.fromstring(b"\xef\xbb\xbf<doc>hi</doc>")
        assert root.tag == "doc"
        assert root.text == "hi"

    @pytest.mark.parametrize("encoding", ["utf-16-le", "utf-16-be"])
    def test_fromstring_utf16_without_bom(self, encoding):
        # UTF-16 (LE/BE) bytes without a BOM are decoded by the native parser.
        root = P.fromstring("<doc>hi</doc>".encode(encoding))
        assert root.tag == "doc"
        assert root.text == "hi"

    def test_parse_treats_str_and_bytes_as_path(self):
        # Like lxml, parse() interprets str/bytes as a filename, not inline XML.
        with pytest.raises(OSError):
            P.parse("<a/>")
        with pytest.raises(OSError):
            P.parse(b"<a/>")

    def test_parse_accepts_file_like(self):
        import io

        root = P.parse(io.BytesIO(b"<doc>hi</doc>")).getroot()
        assert root.tag == "doc"

    def test_xpath_default_node_visit_budget_caps_etree_traversal(self):
        """etree XPath must preserve the native visit cap by default.

        The vulnerable behavior set ``MAX_XPATH_NODE_VISITS`` to ``sys.maxsize``;
        a wide attacker-controlled tree therefore returned every matching node
        instead of aborting at the native anti-DoS budget. All public etree XPath
        facades delegate through the same capped path and should raise here.
        """
        count = pyuppsala.DEFAULT_MAX_XPATH_NODE_VISITS + 1_000
        root = P.fromstring(sibling_xml(count))
        evaluators = (
            lambda: root.xpath("//a"),
            lambda: P.ElementTree(root).xpath("//a"),
            lambda: P.XPath("//a")(root),
            lambda: P.XPathEvaluator(root)("//a"),
        )

        assert P.MAX_XPATH_NODE_VISITS == pyuppsala.DEFAULT_MAX_XPATH_NODE_VISITS
        for evaluate in evaluators:
            with pytest.raises(P.XPathEvalError):
                evaluate()

    def test_xpath_node_visit_budget_can_be_raised_for_trusted_documents(
        self, monkeypatch
    ):
        """Trusted callers can still opt into larger etree XPath traversals.

        The security fix changes only the default. Applications that know both
        the document and expression are trusted may explicitly raise the module
        budget and retain the previous large-document compatibility behavior.
        """
        count = pyuppsala.DEFAULT_MAX_XPATH_NODE_VISITS + 1_000
        monkeypatch.setattr(
            P, "MAX_XPATH_NODE_VISITS", pyuppsala.DEFAULT_MAX_XPATH_NODE_VISITS * 4
        )

        root = P.fromstring(sibling_xml(count))
        assert len(root.xpath("//a")) == count

    def test_empty_elementtree_convenience_methods(self):
        tree = P.ElementTree()

        for method in (
            lambda: tree.find("x"),
            lambda: tree.findall("x"),
            lambda: tree.findtext("x", default="D"),
            lambda: list(tree.iterfind("x")),
            lambda: tree.xpath("//x"),
        ):
            with pytest.raises(AssertionError, match="missing root"):
                method()

        assert list(tree.iter()) == []

    def test_empty_elementtree_write_raises_clear_error(self, tmp_path):
        import io

        tree = P.ElementTree()
        with pytest.raises(AssertionError, match="missing root"):
            P.tostring(tree, encoding="unicode")
        with pytest.raises(AssertionError, match="missing root"):
            tree.write(io.BytesIO())
        with pytest.raises(AssertionError, match="missing root"):
            tree.write(tmp_path / "empty.xml", encoding="unicode")

    def test_elementtree_schema_validation_uses_selected_root(self):
        # XMLSchema.validate() serializes the tree it receives.  A tree rooted
        # at <a/> must validate as <a/>, not as the original <r> document.
        root = P.fromstring("<r><a/><b>secret</b></r>")
        tree = P.ElementTree(root[0])
        child_schema = P.XMLSchema(
            P.fromstring(
                "<xs:schema xmlns:xs='http://www.w3.org/2001/XMLSchema'>"
                "<xs:element name='a'/>"
                "</xs:schema>"
            )
        )
        document_schema = P.XMLSchema(
            P.fromstring(
                "<xs:schema xmlns:xs='http://www.w3.org/2001/XMLSchema'>"
                "<xs:element name='r'/>"
                "</xs:schema>"
            )
        )

        assert P.tostring(tree, encoding="unicode") == "<a/>"
        assert child_schema.validate(tree) is True
        assert document_schema.validate(tree) is False

    def test_elementtree_write_unicode_path_uses_utf8(self, tmp_path):
        path = tmp_path / "unicode.xml"
        P.ElementTree(P.fromstring("<doc>caf&#233;</doc>")).write(
            path,
            encoding="unicode",
        )
        assert path.read_bytes() == "<doc>caf\u00e9</doc>".encode("utf-8")

    def test_tostring_rejects_non_xml_method(self):
        el = P.fromstring("<a>x</a>")
        assert P.tostring(el, method="xml", encoding="unicode") == "<a>x</a>"
        for method in ("html", "text", "c14n"):
            with pytest.raises(NotImplementedError):
                P.tostring(el, method=method)

    def test_tostring_rejects_unexpected_kwargs(self):
        # Unsupported lxml options (or typos) must not be silently dropped.
        el = P.fromstring("<a>x</a>")
        with pytest.raises(TypeError, match="with_tail"):
            P.tostring(el, encoding="unicode", with_tail=False)

    def test_mutation_rejects_non_element(self):
        # Passing a non-element to a mutation method raises TypeError (like
        # lxml), not a stray AttributeError, for every entry point.
        root = P.fromstring("<r><a/></r>")
        with pytest.raises(TypeError):
            root.append("x")
        with pytest.raises(TypeError):
            root.insert(0, 123)
        with pytest.raises(TypeError):
            root.replace(root[0], "x")
        with pytest.raises(TypeError):
            root[0].addnext("x")
        with pytest.raises(TypeError):
            root[0].addprevious("x")
        with pytest.raises(TypeError):
            root[0] = "x"

    def test_index_normalizes_negative_bounds(self):
        # Negative start/stop count from the end, like list.index / lxml.
        root = P.fromstring("<r><a/><b/><c/></r>")
        b = root[1]
        assert root.index(b) == 1
        assert root.index(b, -2) == 1  # search starts at index 1
        assert root.index(b, 0, -1) == 1  # b is before the last child
        with pytest.raises(ValueError):
            root.index(b, -1)  # search starts at the last child, b is earlier
        with pytest.raises(ValueError):
            root.index(b, 0, -2)  # range excludes index 1

    def test_clear_removes_children_attributes_text_and_tail(self):
        root = P.fromstring('<r><a x="1">t<b/>tail</a>after<c/></r>')
        a = root[0]
        a.clear()
        assert a.text is None
        assert a.tail is None
        assert len(a) == 0
        assert a.items() == []
        assert P.tostring(root, encoding="unicode") == "<r><a/><c/></r>"

    def test_clear_can_keep_tail(self):
        root = P.fromstring('<r><a x="1">t<b/>tail</a>after<c/></r>')
        a = root[0]
        a.clear(keep_tail=True)
        assert a.text is None
        assert a.tail == "after"
        assert len(a) == 0
        assert a.items() == []
        assert P.tostring(root, encoding="unicode") == "<r><a/>after<c/></r>"

    def test_clear_preserves_detached_child_payload(self):
        """clear should not wipe data from children still referenced by callers."""
        root = P.fromstring('<r><a x="1">t<b y="2">inner<c/>deep</b>tail</a></r>')
        a = root[0]
        b = a[0]
        child = b[0]

        a.clear()

        assert b.getparent() is None
        assert b.tag == "b"
        assert b.get("y") == "2"
        assert b.text == "inner"
        assert child.tag == "c"
        assert child.tail == "deep"

        root.append(b)
        assert P.tostring(root, encoding="unicode") == (
            '<r><a/><b y="2">inner<c/>deep</b></r>'
        )

    def test_clear_preserves_detached_tail_node_payload(self):
        """clear should detach following tail nodes without clearing their text."""
        root = P.fromstring("<r><a/>tail<c/></r>")
        a = root[0]
        tail_node = a._node.next_sibling

        assert tail_node.text == "tail"
        a.clear()

        assert a.tail is None
        assert tail_node.parent is None
        assert tail_node.text == "tail"

    def test_namespaced_attribute_delete_is_exact(self):
        # Two attributes share a local name in different namespaces; deleting one
        # via Clark notation must not remove the other.
        el = P.Element("e", nsmap={"a": "http://a", "b": "http://b"})
        el.set("{http://a}k", "1")
        el.set("{http://b}k", "2")
        del el.attrib["{http://a}k"]
        assert el.get("{http://a}k") is None
        assert el.get("{http://b}k") == "2"

    def test_plain_attribute_ops_are_no_namespace(self):
        # A plain key refers to the no-namespace attribute, never a namespaced
        # attribute that merely shares the local name.
        el = P.Element("e", nsmap={"a": "http://a"})
        el.set("k", "plain")
        el.set("{http://a}k", "ns")
        assert el.get("k") == "plain"
        assert el.get("{http://a}k") == "ns"
        del el.attrib["k"]  # removes only the no-namespace one
        assert el.get("k") is None
        assert el.keys() == ["{http://a}k"]

    def test_attribute_key_errors_use_neutral_wording(self):
        """Attribute-key validation errors should not describe keys as tags."""
        root = P.fromstring("<r/>")

        with pytest.raises(ValueError) as excinfo:
            root.get("{urn")
        msg = str(excinfo.value)
        assert "Invalid etree key" in msg
        assert "tag" not in msg.lower()

        with pytest.raises(TypeError) as excinfo:
            root.get(object())
        msg = str(excinfo.value)
        assert "Invalid etree key" in msg
        assert "tag" not in msg.lower()

        class ReprKey:
            def __repr__(self):
                return "<bad-key>"

        with pytest.raises(TypeError) as excinfo:
            root.get(ReprKey())
        msg = str(excinfo.value)
        assert "Invalid etree key <bad-key>" in msg

    def test_attribute_key_text_getter_errors_propagate(self):
        """Non-AttributeError failures from key.text should be preserved."""

        class BadQNameLike:
            @property
            def text(self):
                raise RuntimeError("text exploded")

        root = P.fromstring("<r/>")
        with pytest.raises(RuntimeError, match="text exploded"):
            root.get(BadQNameLike())

    def test_tag_filter_text_getter_errors_propagate(self):
        """Non-AttributeError failures from tag.text should be preserved."""

        class BadQNameLike:
            @property
            def text(self):
                raise RuntimeError("tag text exploded")

        root = P.fromstring("<r><a/></r>")
        with pytest.raises(RuntimeError, match="tag text exploded"):
            root.fast_count(BadQNameLike())

    def test_tag_filter_errors_use_python_repr(self):
        """Invalid tag filters should use the Python repr in errors."""

        class ReprTag:
            def __repr__(self):
                return "<bad-tag>"

        root = P.fromstring("<r><a/></r>")
        with pytest.raises(TypeError) as excinfo:
            root.fast_count(ReprTag())
        assert "Invalid tag name <bad-tag>" in str(excinfo.value)

    def test_fast_bulk_scans_match_iter_and_exact_attributes(self):
        root = P.fromstring(
            "<r>"
            "<item id='1'/>"
            "<skip/>"
            "<item id='2' xmlns:p='urn:p' p:id='20'/>"
            "<!--comment--><?pi value?>"
            "</r>"
        )

        assert root.fast_count() == len(list(root.iter()))
        assert root.fast_count("item") == 2
        assert root.fast_count(P.QName("item")) == 2
        assert root.fast_count("*") == 4
        assert root.fast_has("item") is True
        assert root.fast_has(P.QName("item")) is True
        assert root.fast_has("missing") is False
        assert root.fast_has("*") is True
        assert root.fast_sum_int_attr("id", "item") == 3
        assert root.fast_sum_int_attr("missing", "item") == 0
        assert root.fast_collect_attr("id", "item") == ["1", "2"]
        assert root.fast_collect_attr("missing", "item") == []
        assert root.fast_collect_attr(P.QName("urn:p", "id"), "item") == ["20"]

    def test_fast_collect_grouped_text_matches_nested_iter_shape(self):
        root = P.fromstring(
            "<md:EntityDescriptor "
            "xmlns:md='urn:oasis:names:tc:SAML:2.0:metadata' "
            "xmlns:mdattr='urn:oasis:names:tc:SAML:metadata:attribute' "
            "xmlns:saml='urn:oasis:names:tc:SAML:2.0:assertion'>"
            "<md:Extensions>"
            "<mdattr:EntityAttributes>"
            "<saml:Attribute Name='category'>"
            "<saml:AttributeValue> one </saml:AttributeValue>"
            "<saml:AttributeValue>two</saml:AttributeValue>"
            "</saml:Attribute>"
            "<saml:Attribute>"
            "<saml:AttributeValue> missing-name </saml:AttributeValue>"
            "</saml:Attribute>"
            "</mdattr:EntityAttributes>"
            "</md:Extensions>"
            "</md:EntityDescriptor>"
        )

        assert root.fast_collect_grouped_text(
            "{urn:oasis:names:tc:SAML:metadata:attribute}EntityAttributes",
            "{urn:oasis:names:tc:SAML:2.0:assertion}Attribute",
            "Name",
            "{urn:oasis:names:tc:SAML:2.0:assertion}AttributeValue",
        ) == [("category", ["one", "two"]), (None, ["missing-name"])]

    def test_fast_sum_int_attr_rejects_non_integer_values(self):
        root = P.fromstring("<r><item n='1'/><item n='x'/></r>")
        with pytest.raises(ValueError, match="not a valid integer"):
            root.fast_sum_int_attr("n", "item")

    def test_constructed_xml_names_are_validated(self):
        # XML names are serialized as markup, so invalid names must be rejected
        # before they can inject tag delimiters, attributes, or bogus prefixes.
        with pytest.raises(ValueError):
            P.Element("root/><evil")
        with pytest.raises(ValueError):
            P.Element("root", {"bad name": "1"})
        with pytest.raises(ValueError):
            P.Element("root", nsmap={'p injected="1"': "urn:x"})
        with pytest.raises(ValueError):
            P.register_namespace('p injected="1"', "urn:x")
        # The xml/xmlns prefixes are reserved by the XML Namespaces spec.
        with pytest.raises(ValueError):
            P.register_namespace("xml", "urn:x")
        with pytest.raises(ValueError):
            P.register_namespace("xmlns", "urn:x")

        root = P.Element("root")
        with pytest.raises(ValueError):
            P.SubElement(root, 'x/><evil attr="1"')
        with pytest.raises(ValueError):
            root.set('a="v"/><evil foo', "z")
        with pytest.raises(ValueError):
            root.tag = 'safe injected="1"'

    def test_valid_constructed_xml_names_still_work(self):
        root = P.Element("{urn:x}root", nsmap={"x": "urn:x"})
        child = P.SubElement(root, "{urn:x}child")
        child.set("{urn:y}attr", "v")
        # The validation guard should not reject legitimate local names,
        # prefixes, default namespace handling, or namespaced attributes.
        roundtrip = P.fromstring(P.tostring(root, encoding="unicode"))
        assert roundtrip.tag == "{urn:x}root"
        assert roundtrip[0].tag == "{urn:x}child"
        assert roundtrip[0].get("{urn:y}attr") == "v"

    def test_supplementary_plane_xml_names_are_valid(self):
        local = "\U00010000name"
        prefix = "\U00010000p"
        root = P.Element("{urn:x}%s" % local, nsmap={prefix: "urn:x"})
        root.set(local, "value")

        roundtrip = P.fromstring(P.tostring(root, encoding="unicode"))
        assert roundtrip.tag == "{urn:x}%s" % local
        assert roundtrip.get(local) == "value"

    def test_cross_tree_membership_is_rejected(self):
        # node_id is per-document; a node from another tree whose id collides
        # must not be treated as a child by `in`, index(), remove(), replace().
        t1 = P.Element("r")
        P.SubElement(t1, "c")
        t2 = P.Element("x")
        y = P.SubElement(t2, "y")  # y.parent.node_id == r.node_id (both roots)

        assert y not in t1
        with pytest.raises(ValueError):
            t1.index(y)
        with pytest.raises(ValueError):
            t1.remove(y)
        with pytest.raises(ValueError):
            t1.replace(y, P.Element("z"))
        # t1 is untouched and t2 still owns y.
        assert [e.tag for e in t1] == ["c"]
        assert y.getparent().tag == "x"

    def test_cross_tree_move_preserves_cdata_tail(self):
        src = P.fromstring(
            "<src><item/><![CDATA[tail]]></src>",
            P.XMLParser(strip_cdata=False),
        )
        dst = P.Element("dst")
        dst.append(src[0])
        assert (
            P.tostring(dst, encoding="unicode")
            == "<dst><item/><![CDATA[tail]]></dst>"
        )

    def test_cross_tree_move_keeps_inherited_prefix(self):
        # A prefix declared on an ancestor outside the moved subtree must stay
        # declared after the move, so prefixed names serialize correctly.
        src = P.fromstring(
            '<root xmlns:a="urn:a"><keep><moveme><a:inner/></moveme></keep></root>'
        )
        dst = P.Element("dst")
        dst.append(src.find(".//moveme"))
        out = P.tostring(dst, encoding="unicode")
        # Re-parse: a:inner must still resolve to urn:a.
        moved = P.fromstring(out)[0]
        assert moved.tag == "moveme"
        assert moved[0].tag == "{urn:a}inner"

    def test_cross_tree_move_keeps_inherited_default_ns(self):
        # A default namespace inherited from an ancestor must survive the move
        # so the whole subtree stays in that namespace.
        src = P.fromstring(
            '<root xmlns="urn:d"><keep><moveme><inner/></moveme></keep></root>'
        )
        dst = P.Element("dst")
        dst.append(src.find(".//{urn:d}moveme"))
        moved = P.fromstring(P.tostring(dst, encoding="unicode"))[0]
        assert moved.tag == "{urn:d}moveme"
        assert moved[0].tag == "{urn:d}inner"

    def test_tag_setter_reuses_inherited_default_ns(self):
        # Renaming into a namespace declared as the default on an ancestor must
        # reuse that default rather than forcing a generated prefix.
        root = P.fromstring('<root xmlns="urn:d"><child/></root>')
        root[0].tag = "{urn:d}renamed"
        assert P.tostring(root, encoding="unicode") == (
            '<root xmlns="urn:d"><renamed/></root>'
        )

    def test_nsmap_default_on_bare_tag_preserves_uri(self):
        # Issue #6 item 4: Element(tag, nsmap={None: uri}) with a bare tag used
        # to serialize as xmlns="" (URI lost). The declaration is preserved
        # without changing the element's expanded name, matching lxml.
        uri = "http://www.opengis.net/kml/2.2"
        root = P.Element("kml", nsmap={None: uri})
        assert P.tostring(root, encoding="unicode") == '<kml xmlns="%s"/>' % uri
        assert root.tag == "kml"
        reparsed = P.fromstring(P.tostring(root, encoding="unicode"))
        assert reparsed.tag == "{%s}kml" % uri

    def test_nsmap_default_preserves_bare_descendants(self):
        # A default declaration controls lexical output but does not change the
        # expanded names used by .tag and find().
        uri = "http://www.opengis.net/kml/2.2"
        root = P.Element("kml", nsmap={None: uri})
        document = P.SubElement(root, "Document")
        placemark = P.SubElement(document, "Placemark")

        assert [root.tag, document.tag, placemark.tag] == [
            "kml",
            "Document",
            "Placemark",
        ]
        assert root.find("Document") is document
        assert P.tostring(root, encoding="unicode") == (
            '<kml xmlns="%s"><Document><Placemark/></Document></kml>' % uri
        )

    def test_set_xmlns_declares_default_namespace(self):
        # Issue #6 item 3: set("xmlns", uri) is a namespace declaration, not an
        # xmlns_ attribute. The declaration does not rename the element.
        uri = "http://www.opengis.net/kml/2.2"
        root = P.Element("kml")
        root.set("xmlns", uri)
        out = P.tostring(root, encoding="unicode")
        assert "xmlns_" not in out, out
        assert out == '<kml xmlns="%s"/>' % uri
        assert root.tag == "kml"
        assert root.get("xmlns") is None  # not stored as an attribute

    def test_set_xmlns_preserves_existing_and_added_descendants(self):
        uri = "http://www.opengis.net/kml/2.2"
        root = P.Element("kml")
        document = P.SubElement(root, "Document")
        placemark = P.SubElement(document, "Placemark")

        # Existing and subsequently added bare descendants keep their expanded
        # names while the explicit declaration is retained in lexical output.
        root.set("xmlns", uri)
        network_link = P.SubElement(root, "NetworkLink")

        # A detached bare subtree added later is updated as a whole.
        folder = P.Element("Folder")
        folder_placemark = P.SubElement(folder, "Placemark")
        root.append(folder)

        assert [
            root.tag,
            document.tag,
            placemark.tag,
            network_link.tag,
            folder.tag,
            folder_placemark.tag,
        ] == [
            "kml",
            "Document",
            "Placemark",
            "NetworkLink",
            "Folder",
            "Placemark",
        ]
        out = P.tostring(root, encoding="unicode")
        assert 'xmlns=""' not in out
        assert out == (
            '<kml xmlns="%s"><Document><Placemark/></Document>'
            "<NetworkLink/><Folder><Placemark/></Folder></kml>" % uri
        )

    def test_set_xmlns_replaces_declaration_without_renaming_bare_tree(self):
        root = P.Element("root")
        child = P.SubElement(root, "child")

        root.set("xmlns", "urn:a")
        root.set("xmlns", "urn:b")

        assert root.tag == "root"
        assert child.tag == "child"
        assert P.tostring(root, encoding="unicode") == (
            '<root xmlns="urn:b"><child/></root>'
        )

    def test_set_xmlns_does_not_rebind_existing_qnames(self):
        root = P.fromstring('<root xmlns="urn:a"><child/></root>')
        root.set("xmlns", "urn:b")

        assert root.tag == "{urn:a}root"
        assert root[0].tag == "{urn:a}child"
        out = P.tostring(root, encoding="unicode")
        assert out == (
            '<ns0:root xmlns="urn:b" xmlns:ns0="urn:a">'
            '<child xmlns="urn:a"/></ns0:root>'
        )
        reparsed = P.fromstring(out)
        assert reparsed.tag == "{urn:a}root"
        assert reparsed[0].tag == "{urn:a}child"

    def test_default_namespace_propagation_respects_undeclaration(self):
        uri = "http://www.opengis.net/kml/2.2"
        root = P.Element("kml", nsmap={None: uri})
        plain = P.Element("plain", nsmap={None: ""})
        leaf = P.SubElement(plain, "leaf")
        root.append(plain)

        assert root.tag == "kml"
        assert plain.tag == "plain"
        assert leaf.tag == "leaf"
        assert P.tostring(root, encoding="unicode") == (
            '<kml xmlns="%s"><plain xmlns=""><leaf/></plain></kml>' % uri
        )

    def test_set_xmlns_prefixed_declares_prefix(self):
        # set("xmlns:p", uri) declares prefix p rather than setting an attribute.
        el = P.Element("a")
        el.set("xmlns:foo", "urn:foo")
        out = P.tostring(el, encoding="unicode")
        assert out == '<a xmlns:foo="urn:foo"/>', out

    def test_set_xmlns_rejects_empty_prefixed_name(self):
        el = P.Element("a")
        with pytest.raises(ValueError, match="prefix must not be empty"):
            el.set("xmlns:", "urn:foo")
        assert P.tostring(el, encoding="unicode") == "<a/>"

    def test_index_non_element_raises_valueerror(self):
        root = P.fromstring("<r><a/></r>")
        with pytest.raises(ValueError):
            root.index("not-an-element")

    def test_xpath_variables_raise(self):
        root = P.fromstring("<a><b/></a>")
        with pytest.raises(NotImplementedError):
            root.xpath("//b", x=1)
        with pytest.raises(NotImplementedError):
            P.XPath("//b")(root, x=1)
        with pytest.raises(NotImplementedError):
            P.XPathEvaluator(root)("//b", x=1)

    def test_xpath_constructors_reject_unknown_kwargs(self):
        # Unsupported options (or typos) must not be silently dropped.
        root = P.fromstring("<a><b/></a>")
        with pytest.raises(TypeError):
            P.XPath("//b", smart_strings=False)
        with pytest.raises(TypeError):
            P.XPathEvaluator(root, regexp=False)

    def test_parser_encoding_override(self):
        # encoding= overrides the declared encoding for byte input.
        raw = '<?xml version="1.0"?><x>caf\u00e9</x>'.encode("latin-1")
        root = P.fromstring(raw, P.XMLParser(encoding="latin-1"))
        assert root.text == "caf\u00e9"
        # An unknown codec surfaces as XMLSyntaxError, not a silent miss.
        with pytest.raises(P.XMLSyntaxError):
            P.fromstring(b"<x/>", P.XMLParser(encoding="not-a-real-codec"))

    def test_iter_star_excludes_comments(self):
        root = P.fromstring("<r><a/><!--c--><b/></r>")
        assert [e.tag for e in root.iter("*")] == ["r", "a", "b"]
        assert [
            "#" if not isinstance(e.tag, str) else e.tag for e in root.iter()
        ] == ["r", "a", "#", "b"]

    def test_find_with_nsmap_default_namespace(self):
        # nsmap has a None key for the default namespace; find/findall must not
        # raise TypeError while building the selector cache key.
        root = P.fromstring(
            '<r xmlns="urn:d" xmlns:a="urn:a"><a:x/><y/></r>'
        )
        ns = root.nsmap
        assert None in ns and "a" in ns
        assert root.find(".//{urn:a}x") is not None
        assert [e.tag for e in root.findall("a:x", ns)] == ["{urn:a}x"]

    def test_generated_prefix_does_not_collide(self):
        # A parsed document already using ns0 must keep that binding; a generated
        # prefix for a new namespace must not reuse (and redeclare) ns0.
        src = P.fromstring('<r xmlns:ns0="urn:existing"><ns0:keep/></r>')
        P.SubElement(src, "{urn:new}item")
        out = P.tostring(src, encoding="unicode")
        assert 'xmlns:ns0="urn:existing"' in out  # original binding intact
        assert "urn:new" in out
        # The new namespace uses a different prefix, not ns0.
        assert 'ns0="urn:new"' not in out

    def test_xpath_text_selection_returns_strings(self):
        # A text()/CDATA node-set yields plain strings (like lxml smart-strings),
        # not _Element node proxies.
        root = P.fromstring("<r>a<b>x</b>c</r>")
        res = root.xpath("//text()")
        assert res == ["a", "x", "c"]
        assert all(isinstance(s, str) for s in res)
        # Element selections still come back as elements.
        assert [e.tag for e in root.xpath("//b")] == ["b"]

    def test_huge_tree_entity_limit_fits_usize(self):
        # huge_tree must not overflow the native usize max_entity_expansion;
        # this is a regression guard for 32-bit builds where 1<<40 > usize.
        assert P._HUGE_ENTITY <= sys.maxsize
        root = P.fromstring("<r><a/></r>", P.XMLParser(huge_tree=True))
        assert root.tag == "r"

    def test_dump_forwards_kwargs(self, capsys):
        root = P.fromstring("<a>x</a>")
        # xml_declaration reaches tostring and prepends the declaration.
        P.dump(root, xml_declaration=True)
        out = capsys.readouterr().out
        assert out.startswith('<?xml version="1.0"?>')
        assert "<a>x</a>" in out
        # Unsupported/typo kwargs are rejected by tostring, not silently dropped.
        with pytest.raises(TypeError):
            P.dump(root, bogus=True)

    def test_remove_comment_merges_surrounding_text(self):
        # Removing a comment/PI must merge the text it split, so .text/.tail
        # expose a single contiguous run as in lxml.
        root = P.fromstring("<a>t<!--c-->u<b/></a>", P.XMLParser(remove_comments=True))
        assert root.text == "tu"
        assert P.tostring(root, encoding="unicode") == "<a>tu<b/></a>"
        # Same for a removed PI splitting a tail run.
        root = P.fromstring("<a><b/>x<?pi y?>z</a>", P.XMLParser(remove_pis=True))
        assert root[0].tail == "xz"


DOCTYPE_DOC = '<!DOCTYPE root SYSTEM "r.dtd"><root><a/></root>'


@requires_lxml
class TestDoctypeDifferential:
    """DOCTYPE round-trip and docinfo vs lxml (uppsala 0.5.0)."""

    def test_docinfo_doctype_matches_lxml(self):
        pt = P.ElementTree(P.fromstring(DOCTYPE_DOC))
        lt = L.ElementTree(L.fromstring(DOCTYPE_DOC))
        assert pt.docinfo.doctype == lt.docinfo.doctype

    def test_docinfo_doctype_empty_when_absent(self):
        pt = P.ElementTree(P.fromstring("<root/>"))
        lt = L.ElementTree(L.fromstring("<root/>"))
        # lxml returns "" (not None) for a document without a DOCTYPE.
        assert pt.docinfo.doctype == lt.docinfo.doctype == ""

    def test_tostring_tree_includes_doctype(self):
        pt = P.ElementTree(P.fromstring(DOCTYPE_DOC))
        lt = L.ElementTree(L.fromstring(DOCTYPE_DOC))
        assert P.tostring(pt, encoding="unicode") == L.tostring(lt, encoding="unicode")

    def test_tostring_element_omits_doctype(self):
        pr = P.fromstring(DOCTYPE_DOC)
        lr = L.fromstring(DOCTYPE_DOC)
        # Serializing a bare element never emits the DOCTYPE in lxml.
        assert P.tostring(pr, encoding="unicode") == L.tostring(lr, encoding="unicode")

    def test_tostring_explicit_doctype_kwarg(self):
        pr = P.fromstring("<root><a/></root>")
        lr = L.fromstring("<root><a/></root>")
        assert P.tostring(pr, encoding="unicode", doctype="<!DOCTYPE x>") == L.tostring(
            lr, encoding="unicode", doctype="<!DOCTYPE x>"
        )


class TestDoctypeStandalone:
    """DOCTYPE behavior that does not depend on lxml."""

    def test_docinfo_doctype_value(self):
        tree = P.ElementTree(P.fromstring(DOCTYPE_DOC))
        assert tree.docinfo.doctype == '<!DOCTYPE root SYSTEM "r.dtd">'

    def test_tree_round_trips_doctype(self):
        tree = P.ElementTree(P.fromstring(DOCTYPE_DOC))
        assert (
            P.tostring(tree, encoding="unicode")
            == '<!DOCTYPE root SYSTEM "r.dtd">\n<root><a/></root>'
        )

    def test_explicit_doctype_overrides_preserved(self):
        tree = P.ElementTree(P.fromstring(DOCTYPE_DOC))
        out = P.tostring(tree, encoding="unicode", doctype="<!DOCTYPE other>")
        assert out == "<!DOCTYPE other>\n<root><a/></root>"


# ---------------------------------------------------------------------------
# XSLT 1.0 transformation
# ---------------------------------------------------------------------------

# An identity-ish stylesheet that strips ds:Signature and drops empty-text
# whitespace nodes -- the shape pyFF's tidy.xsl relies on.
TIDY_XSLT = (
    '<xsl:stylesheet version="1.0"'
    ' xmlns:xsl="http://www.w3.org/1999/XSL/Transform"'
    ' xmlns:ds="http://www.w3.org/2000/09/xmldsig#">'
    '<xsl:output method="xml" omit-xml-declaration="yes"/>'
    '<xsl:template match="@*|node()">'
    '<xsl:copy><xsl:apply-templates select="@*|node()"/></xsl:copy>'
    "</xsl:template>"
    '<xsl:template match="ds:Signature"/>'
    "</xsl:stylesheet>"
)

XSLT_DOC = (
    '<root xmlns:ds="http://www.w3.org/2000/09/xmldsig#">'
    "<a>keep</a><ds:Signature>drop</ds:Signature><b>also</b>"
    "</root>"
)


class TestXSLT:
    @requires_lxml
    def test_tidy_matches_lxml(self):
        pres = P.XSLT(P.fromstring(TIDY_XSLT))(P.fromstring(XSLT_DOC)).getroot()
        lres = L.XSLT(L.fromstring(TIDY_XSLT.encode()))(L.fromstring(XSLT_DOC.encode())).getroot()
        assert L.canonicalize(P.tostring(pres, encoding="unicode")) == L.canonicalize(
            L.tostring(lres).decode()
        )

    @requires_lxml
    def test_value_of_matches_lxml(self):
        ss = (
            '<xsl:stylesheet version="1.0"'
            ' xmlns:xsl="http://www.w3.org/1999/XSL/Transform">'
            '<xsl:output method="xml" omit-xml-declaration="yes"/>'
            '<xsl:template match="/"><out><xsl:value-of select="/a"/></out></xsl:template>'
            "</xsl:stylesheet>"
        )
        p = str(P.XSLT(P.fromstring(ss))(P.fromstring("<a>hi</a>")))
        assert "<out>hi</out>" in p

    def test_result_getroot_and_str(self):
        result = P.XSLT(P.fromstring(TIDY_XSLT))(P.fromstring(XSLT_DOC))
        # Signature stripped, two element children remain.
        root = result.getroot()
        kids = [c.tag for c in root]
        assert kids == ["a", "b"]
        assert isinstance(str(result), str)
        assert isinstance(bytes(result), bytes)

    def test_error_log_empty_on_success(self):
        t = P.XSLT(P.fromstring(TIDY_XSLT))
        t(P.fromstring(XSLT_DOC))
        assert t.error_log == []

    def test_bad_stylesheet_raises_parse_error(self):
        with pytest.raises(P.XSLTParseError):
            P.XSLT(P.fromstring("<notxsl/>"))

    def test_undeclared_parameter_is_ignored(self):
        """Supplying an undeclared parameter leaves the transformation unchanged."""
        t = P.XSLT(P.fromstring(TIDY_XSLT))
        assert str(t(P.fromstring(XSLT_DOC), some_param="'x'")) == str(t(P.fromstring(XSLT_DOC)))

    def test_regexp_false_rejected(self):
        # EXSLT regexp is always on; an explicit request to disable it must not
        # be silently ignored.
        with pytest.raises(NotImplementedError):
            P.XSLT(P.fromstring(TIDY_XSLT), regexp=False)

    def test_profile_run_rejected(self):
        # There is no profiler; profile_run=True must not silently no-op.
        t = P.XSLT(P.fromstring(TIDY_XSLT))
        with pytest.raises(NotImplementedError):
            t(P.fromstring(XSLT_DOC), profile_run=True)

    def test_xslt_exception_hierarchy(self):
        assert issubclass(P.XSLTParseError, P.XSLTError)
        assert issubclass(P.XSLTApplyError, P.XSLTError)
        assert issubclass(P.XSLTError, P.LxmlError)

    # -- transform_document fast path -------------------------------------
    #
    # The facade routes a whole-document input through the native
    # ``transform_document`` fast path only when the output is provably
    # identical to the string path (see ``_whole_document_source``). These
    # tests pin both the guard's disqualifiers and the output equivalence.

    def test_transform_document_fast_path_matches_string_path(self):
        t = P.XSLT(P.fromstring(TIDY_XSLT))
        src = P.fromstring(XSLT_DOC)
        assert P.XSLT._whole_document_source(src) is not None
        fast = str(t(src))
        slow = t._native.transform(P.tostring(src, encoding="unicode"))
        assert fast == slow

    def test_whole_document_source_accepts_root_element_and_tree(self):
        root = P.fromstring(XSLT_DOC)
        doc = P.XSLT._whole_document_source(root)
        assert doc is not None
        assert P.XSLT._whole_document_source(root.getroottree()) is doc

    def test_whole_document_source_rejects_non_root_element(self):
        root = P.fromstring(XSLT_DOC)
        assert P.XSLT._whole_document_source(root[0]) is None

    def test_whole_document_source_rejects_non_pyuppsala_input(self):
        assert P.XSLT._whole_document_source("<root/>") is None
        assert P.XSLT._whole_document_source(None) is None

    def test_whole_document_source_rejects_doctype(self):
        # The string path never serializes the DOCTYPE, so the document path
        # (which would expose it to the engine) must not be used.
        root = P.fromstring("<!DOCTYPE root><root/>")
        assert P.XSLT._whole_document_source(root) is None

    def test_whole_document_source_rejects_document_level_comment(self):
        root = P.fromstring("<!--top--><root/>")
        assert P.XSLT._whole_document_source(root) is None

    def test_whole_document_source_rejects_document_level_pi(self):
        root = P.fromstring("<?pi data?><root/>")
        assert P.XSLT._whole_document_source(root) is None

    def test_transform_falls_back_for_document_level_comment(self):
        # A disqualified input must produce exactly the string-path output.
        t = P.XSLT(P.fromstring(TIDY_XSLT))
        src = P.fromstring("<!--top-->" + XSLT_DOC)
        assert P.XSLT._whole_document_source(src) is None
        out = str(t(src))
        slow = t._native.transform(P.tostring(src, encoding="unicode"))
        assert out == slow


class TestNativeDocument:
    """Tests for the ``native_document()`` extension bridge."""

    def test_same_document_for_tree_and_elements(self):
        root = P.fromstring("<root><child/></root>")
        tree = root.getroottree()
        doc = P.native_document(root)
        assert P.native_document(tree) is doc
        # Any proxy of the same tree shares the one native Document.
        assert P.native_document(root[0]) is doc

    def test_returns_native_document(self):
        import pyuppsala

        doc = P.native_document(P.fromstring("<root/>"))
        assert isinstance(doc, pyuppsala.Document)
        assert doc.document_element is not None

    def test_mutations_via_native_document_visible_to_proxies(self):
        root = P.fromstring("<root/>")
        doc = P.native_document(root)
        child = doc.create_element("child")
        doc.append_child(doc.document_element, child)
        assert [c.tag for c in root] == ["child"]

    def test_rejects_foreign_inputs(self):
        with pytest.raises(TypeError):
            P.native_document("<root/>")
        with pytest.raises(TypeError):
            P.native_document(None)
        with pytest.raises(TypeError):
            P.native_document(42)


class TestSmartStringsCompat:
    """lxml's smart_strings kwarg is accepted and ignored (pyFF passes it)."""

    NS = {"md": "urn:oasis:names:tc:SAML:2.0:metadata"}
    DOC = (
        '<md:EntitiesDescriptor xmlns:md="urn:oasis:names:tc:SAML:2.0:metadata">'
        '<md:EntityDescriptor entityID="https://a"/>'
        '<md:EntityDescriptor entityID="https://b"/>'
        "</md:EntitiesDescriptor>"
    )

    def test_element_xpath_accepts_smart_strings(self):
        root = P.fromstring(self.DOC)
        res = root.xpath("//md:EntityDescriptor", namespaces=self.NS, smart_strings=False)
        assert len(res) == 2

    def test_attribute_xpath_returns_plain_str(self):
        root = P.fromstring(self.DOC)
        ids = root.xpath(
            "//md:EntityDescriptor/@entityID", namespaces=self.NS, smart_strings=False
        )
        assert ids == ["https://a", "https://b"]
        assert all(type(x) is str for x in ids)

    def test_tree_xpath_accepts_smart_strings(self):
        tree = P.ElementTree(P.fromstring(self.DOC))
        res = tree.xpath("//md:EntityDescriptor", namespaces=self.NS, smart_strings=False)
        assert len(res) == 2

    def test_variables_still_rejected(self):
        root = P.fromstring(self.DOC)
        with pytest.raises(NotImplementedError):
            root.xpath("//md:EntityDescriptor[@entityID=$e]", namespaces=self.NS, e="https://a")


# ---------------------------------------------------------------------------
# XInclude 1.0
# ---------------------------------------------------------------------------


def _write(p, name, content):
    f = p / name
    f.write_text(content, encoding="utf-8")
    return f


class TestXInclude:
    def _setup(self, tmp_path):
        _write(tmp_path, "inc1.xml", '<item id="1"><name>FR</name></item>')
        _write(tmp_path, "inc2.xml", '<item id="2"><name>GR</name></item>')
        _write(tmp_path, "note.txt", "plain text")
        main = (
            '<list xmlns:xi="http://www.w3.org/2001/XInclude">'
            '<xi:include href="inc1.xml"/>tail1'
            '<xi:include href="inc2.xml"/>'
            '<xi:include href="note.txt" parse="text"/>'
            '<xi:include href="missing.xml"><xi:fallback><item id="fb"/></xi:fallback></xi:include>'
            "</list>"
        )
        return _write(tmp_path, "main.xml", main)

    @requires_lxml
    def test_xinclude_matches_lxml(self, tmp_path):
        main = str(self._setup(tmp_path))
        pt = P.parse(main)
        pt.xinclude()
        lt = L.parse(main)
        lt.xinclude()
        assert L.canonicalize(P.tostring(pt.getroot(), encoding="unicode")) == L.canonicalize(
            L.tostring(lt.getroot()).decode()
        )

    def test_xinclude_xml_and_text_and_fallback(self, tmp_path):
        main = str(self._setup(tmp_path))
        tree = P.parse(main)
        tree.xinclude()
        root = tree.getroot()
        ids = [c.get("id") for c in root]
        assert ids == ["1", "2", "fb"]  # two xml includes + fallback element
        assert "plain text" in P.tostring(root, encoding="unicode")
        # no xi:include elements remain
        assert root.find("{http://www.w3.org/2001/XInclude}include") is None

    def test_xinclude_missing_without_fallback_raises(self, tmp_path):
        main = _write(
            tmp_path,
            "bad.xml",
            '<list xmlns:xi="http://www.w3.org/2001/XInclude">'
            '<xi:include href="nope.xml"/></list>',
        )
        tree = P.parse(str(main))
        with pytest.raises(P.XIncludeError):
            tree.xinclude()

    def test_xinclude_rejects_local_path_escape(self, tmp_path):
        """XML-controlled local hrefs must not escape the document directory."""
        base = tmp_path / "base"
        base.mkdir()
        _write(tmp_path, "secret.txt", "TOPSECRET")
        main = _write(
            base,
            "main.xml",
            '<list xmlns:xi="http://www.w3.org/2001/XInclude">'
            '<xi:include href="../secret.txt" parse="text"/></list>',
        )

        tree = P.parse(str(main))
        with pytest.raises(P.XIncludeError):
            tree.xinclude()

    def test_xinclude_rejects_file_url_escape(self, tmp_path):
        """Absolute file: URLs are still checked against the local base."""
        base = tmp_path / "base"
        base.mkdir()
        secret = _write(tmp_path, "secret.txt", "TOPSECRET")
        main = _write(
            base,
            "main.xml",
            '<list xmlns:xi="http://www.w3.org/2001/XInclude">'
            '<xi:include href="%s" parse="text"/></list>' % secret.as_uri(),
        )

        tree = P.parse(str(main))
        with pytest.raises(P.XIncludeError):
            tree.xinclude()

    def test_xinclude_local_path_escape_uses_fallback(self, tmp_path):
        """A blocked local target is a load failure, so fallback remains safe."""
        base = tmp_path / "base"
        base.mkdir()
        _write(tmp_path, "secret.txt", "TOPSECRET")
        main = _write(
            base,
            "main.xml",
            '<list xmlns:xi="http://www.w3.org/2001/XInclude">'
            '<xi:include href="../secret.txt" parse="text">'
            "<xi:fallback>SAFE</xi:fallback></xi:include></list>",
        )

        tree = P.parse(str(main))
        tree.xinclude()
        assert tree.getroot().text == "SAFE"

    def test_xinclude_local_read_size_cap(self, tmp_path, monkeypatch):
        """Local text/XML includes must not buffer unbounded file contents."""
        _write(tmp_path, "big.txt", "0123456789")
        main = _write(
            tmp_path,
            "main.xml",
            '<list xmlns:xi="http://www.w3.org/2001/XInclude">'
            '<xi:include href="big.txt" parse="text"/></list>',
        )
        monkeypatch.setattr(P, "_XINCLUDE_MAX_BYTES", 4)

        tree = P.parse(str(main))
        with pytest.raises(P.XIncludeError):
            tree.xinclude()

    def test_xinclude_nested(self, tmp_path):
        _write(tmp_path, "leaf.xml", "<leaf/>")
        _write(
            tmp_path,
            "mid.xml",
            '<mid xmlns:xi="http://www.w3.org/2001/XInclude"><xi:include href="leaf.xml"/></mid>',
        )
        main = _write(
            tmp_path,
            "top.xml",
            '<top xmlns:xi="http://www.w3.org/2001/XInclude"><xi:include href="mid.xml"/></top>',
        )
        tree = P.parse(str(main))
        tree.xinclude()
        assert tree.getroot().find(".//leaf") is not None

    def test_xinclude_network_blocked_by_default(self):
        # Remote fetches are opt-in (anti-SSRF): a bare remote include with no
        # fallback raises rather than performing the network request.
        root = P.fromstring(
            '<r xmlns:xi="http://www.w3.org/2001/XInclude">'
            '<xi:include href="http://169.254.169.254/x"/></r>'
        )
        with pytest.raises(P.XIncludeError):
            root.xinclude()

    def test_xinclude_network_blocked_uses_fallback(self):
        # A blocked remote target behaves like any other load failure, so its
        # xi:fallback content is spliced in instead.
        root = P.fromstring(
            '<r xmlns:xi="http://www.w3.org/2001/XInclude">'
            '<xi:include href="http://169.254.169.254/x">'
            "<xi:fallback>SAFE</xi:fallback></xi:include></r>"
        )
        root.xinclude()
        assert root.text == "SAFE"


class TestNamespaceSerializationAndCopy:
    """Sub-element serialization keeps inherited namespaces; deepcopy works."""

    DOC = (
        '<md:R xmlns:md="urn:md" xmlns:shibmd="urn:shib">'
        '<md:E entityID="x"><md:X><shibmd:Scope>a</shibmd:Scope></md:X></md:E>'
        "</md:R>"
    )

    def test_subelement_serialization_round_trips(self):
        sub = P.fromstring(self.DOC)[0]  # md:E using inherited shibmd prefix
        s = P.tostring(sub, encoding="unicode")
        assert "xmlns:shibmd" in s
        # must reparse standalone (the bug that broke pyFF)
        P.fromstring(s)

    def test_subelement_serialization_escapes_inherited_namespace_uri(self):
        """Inherited prefixed namespace URIs must stay data when serialized.

        The parser decodes ``&quot;`` in the ancestor's namespace declaration to a
        literal quote. When a child is serialized standalone, etree synthesizes
        that inherited ``xmlns:p`` declaration on the child. The URI must be
        escaped for the new attribute context; otherwise the quote breaks out of
        ``xmlns:p`` and creates a real attacker-controlled attribute.
        """
        root = P.fromstring(
            '<root xmlns:p="urn:&quot; injected=&quot;yes"><p:child/></root>'
        )
        out = P.tostring(root[0], encoding="unicode")
        assert out == '<p:child xmlns:p="urn:&quot; injected=&quot;yes"/>'
        reparsed = P.fromstring(out)
        assert reparsed.tag == '{urn:" injected="yes}child'
        assert reparsed.get("injected") is None

    def test_subelement_serialization_escapes_inherited_default_namespace_uri(self):
        """The same quote breakout must be blocked for default namespaces.

        Default namespace declarations are synthesized as ``xmlns="..."`` when
        a descendant in the inherited default namespace is serialized by itself.
        This covers that branch so both prefixed and unprefixed inherited
        namespace declarations use the same attribute escaping.
        """
        root = P.fromstring(
            '<root xmlns="urn:&quot; injected=&quot;yes"><child/></root>'
        )
        out = P.tostring(root[0], encoding="unicode")
        assert out == '<child xmlns="urn:&quot; injected=&quot;yes"/>'
        reparsed = P.fromstring(out)
        assert reparsed.tag == '{urn:" injected="yes}child'
        assert reparsed.get("injected") is None

    @requires_lxml
    def test_subelement_serialization_matches_lxml(self):
        ps = P.tostring(P.fromstring(self.DOC)[0], encoding="unicode")
        ls = L.tostring(L.fromstring(self.DOC.encode())[0]).decode()
        assert L.canonicalize(ps) == L.canonicalize(ls)

    def test_root_serialization_no_duplicate_ns(self):
        root = P.fromstring('<r xmlns:p="urn:p"><p:c/></r>')
        assert P.tostring(root, encoding="unicode") == '<r xmlns:p="urn:p"><p:c/></r>'

    def test_deepcopy_is_detached_clone(self):
        import copy

        root = P.fromstring(self.DOC)
        ent = root[0]
        clone = copy.deepcopy(ent)
        assert clone.get("entityID") == "x"
        assert clone.getparent() is None  # detached
        # mutating the clone does not touch the original
        clone.set("entityID", "y")
        assert ent.get("entityID") == "x"
        # clone serializes standalone (inherited ns preserved)
        P.fromstring(P.tostring(clone, encoding="unicode"))

    def test_document_invalid_has_error_log(self):
        assert P.DocumentInvalid("x").error_log == []


class TestFromstringMany:
    def test_roots_and_errors_aligned(self):
        from pyuppsala import etree as ET

        results = ET.fromstring_many(["<a x='1'/>", "<broken", b"<b>t</b>"])
        assert results[0].tag == "a" and results[0].get("x") == "1"
        assert isinstance(results[1], ET.XMLSyntaxError)
        assert results[2].tag == "b" and results[2].text == "t"

    def test_identity_and_full_api_on_results(self):
        from pyuppsala import etree as ET

        (root,) = ET.fromstring_many(["<r><c/><c/></r>"])
        assert root[0] is root[0]
        assert [c.tag for c in root.iter("c")] == ["c", "c"]
        assert ET.tostring(root, encoding="unicode") == "<r><c/><c/></r>"

    def test_parser_options_apply(self):
        from pyuppsala import etree as ET

        p = ET.XMLParser(remove_comments=True)
        (root,) = ET.fromstring_many(["<r><!-- gone --><c/></r>"], parser=p)
        assert len(root) == 1 and root[0].tag == "c"

    def test_parser_encoding_override(self):
        from pyuppsala import etree as ET

        p = ET.XMLParser(encoding="latin-1")
        (root,) = ET.fromstring_many(["<r>\xe9</r>".encode("latin-1")], parser=p)
        assert root.text == "é"

    def test_wrong_typed_item_is_per_item_error(self):
        # A non-str/bytes item must come back as an in-place TypeError, not
        # raise for (and so discard) the whole batch.
        from pyuppsala import etree as ET

        results = ET.fromstring_many(["<a/>", 42, None, b"<b/>"])
        assert results[0].tag == "a"
        assert isinstance(results[1], TypeError) and "int" in str(results[1])
        assert isinstance(results[2], TypeError) and "NoneType" in str(results[2])
        assert results[3].tag == "b"

    def test_wrong_typed_item_with_encoding_parser(self):
        # The same per-item TypeError contract holds on the parser-encoding
        # path, which decodes byte items in Python before the native batch.
        from pyuppsala import etree as ET

        p = ET.XMLParser(encoding="latin-1")
        results = ET.fromstring_many([object(), "<r>\xe9</r>".encode("latin-1")], parser=p)
        assert isinstance(results[0], TypeError)
        assert results[1].text == "é"


class TestIterparse:
    def test_default_event_is_end(self):
        events = list(P.iterparse(io.BytesIO(b"<r><a>1</a><b/></r>")))
        assert [(event, elem.tag) for event, elem in events] == [
            ("end", "a"),
            ("end", "b"),
            ("end", "r"),
        ]
        assert events[0][1].text == "1"
        assert P.tostring(events[-1][1], encoding="unicode") == "<r><a>1</a><b/></r>"

    def test_start_end_order(self):
        events = list(P.iterparse(io.BytesIO(b"<r><a/></r>"), events=("start", "end")))
        assert [(event, elem.tag) for event, elem in events] == [
            ("start", "r"),
            ("start", "a"),
            ("end", "a"),
            ("end", "r"),
        ]

    def test_namespace_events(self):
        events = list(
            P.iterparse(
                io.BytesIO(b'<r xmlns="urn:d" xmlns:p="urn:p"><p:a/></r>'),
                events=("start-ns", "end-ns"),
            )
        )
        assert events[:2] == [("start-ns", (None, "urn:d")), ("start-ns", ("p", "urn:p"))]
        assert events[-2:] == [("end-ns", None), ("end-ns", None)]

    def test_comment_and_pi_events(self):
        events = list(
            P.iterparse(
                io.BytesIO(b"<r><!--c--><?go x?></r>"),
                events=("comment", "pi"),
            )
        )
        assert events[0][0] == "comment"
        assert events[0][1].tag is P.Comment
        assert events[0][1].text == "c"
        assert events[1][0] == "pi"
        assert events[1][1].tag is P.ProcessingInstruction
        assert events[1][1].text == "x"

    def test_parser_options_apply_while_streaming(self):
        parser = P.XMLParser(remove_comments=True, strip_cdata=True)
        events = list(
            P.iterparse(
                io.BytesIO(b"<r>a<!--gone--><![CDATA[b]]>c</r>"),
                events=("comment", "end"),
                parser=parser,
            )
        )
        assert [(event, elem.tag) for event, elem in events] == [("end", "r")]
        assert events[0][1].text == "abc"
        assert P.tostring(events[0][1], encoding="unicode") == "<r>abc</r>"

    def test_strip_cdata_false_preserves_cdata_node(self):
        parser = P.XMLParser(strip_cdata=False)
        (event, root) = list(
            P.iterparse(io.BytesIO(b"<r>a<![CDATA[b]]>c</r>"), parser=parser)
        )[-1]
        assert event == "end"
        assert root.text == "abc"
        assert P.tostring(root, encoding="unicode") == "<r>a<![CDATA[b]]>c</r>"

    def test_sources_and_tag_filter(self, tmp_path):
        path = tmp_path / "doc.xml"
        path.write_bytes(b"<r><a/><b/><a/></r>")
        assert [elem.tag for event, elem in P.iterparse(path, tag="a")] == ["a", "a"]

        text_events = list(P.iterparse(io.StringIO("<r><a/></r>")))
        assert text_events[-1][1].tag == "r"

        byte_events = list(P.iterparse(io.BytesIO(b"<r><a/></r>")))
        assert byte_events[-1][1].tag == "r"

    def test_empty_namespace_clark_tag_filter(self):
        """iterparse tag filters should treat '{}local' as no namespace."""
        events = list(
            P.iterparse(
                io.BytesIO(b"<r xmlns:p='urn:p'><a/><p:a/><a/></r>"),
                tag="{}a",
            )
        )
        assert [elem.tag for event, elem in events] == ["a", "a"]

    def test_qname_like_tag_filter(self):
        """iterparse should accept QName-like tag filters with string .text."""

        class QNameLike:
            text = "a"

        events = list(P.iterparse(io.BytesIO(b"<r><a/><b/><a/></r>"), tag=QNameLike()))
        assert [elem.tag for event, elem in events] == ["a", "a"]

    def test_qname_like_tag_filter_rejects_non_string_text(self):
        """iterparse should reject QName-like tag filters with non-string .text."""

        class BadQNameLike:
            text = 42

        with pytest.raises(TypeError, match="Invalid tag name"):
            list(P.iterparse(io.BytesIO(b"<r><a/></r>"), tag=BadQNameLike()))

    def test_iterparse_rejects_non_string_tag_filter(self):
        """iterparse should reject tag filters without string or .text input."""
        with pytest.raises(TypeError, match="Invalid tag name"):
            list(P.iterparse(io.BytesIO(b"<r><a/></r>"), tag=object()))

    def test_yielded_elements_can_be_cleared(self):
        seen = []
        for event, elem in P.iterparse(
            io.BytesIO(b"<r><item><v>1</v></item><item><v>2</v></item></r>"),
            tag="item",
        ):
            assert event == "end"
            seen.append(elem[0].text)
            elem.clear()
            assert P.tostring(elem, encoding="unicode") == "<item/>"
        assert seen == ["1", "2"]

    def test_iterparse_syntax_error_is_etree_exception(self):
        with pytest.raises(P.XMLSyntaxError):
            list(P.iterparse(io.BytesIO(b"<r><a></r>")))


def test_fast_collect_text_matches_iter_text():
    root = P.fromstring(
        '<r xmlns:m="urn:m"><m:h> a </m:h><x><m:h>b</m:h><m:h/></x><m:h>c<i>d</i>e</m:h></r>'
    )
    tag = "{urn:m}h"
    expected = [e.text.strip() for e in root.iter(tag) if e.text is not None]
    assert root.fast_collect_text(tag) == expected == ["a", "b", "c"]
    assert root.fast_collect_text("{urn:m}missing") == []
    # tag=None follows Element.iter(): comments and processing instructions
    # contribute their .text too, elements without leading text are skipped.
    mixed = P.fromstring('<r><!-- note --><?pi some data?><e>t</e><f/><?empty?></r>')
    expected_all = [n.text.strip() for n in mixed.iter() if n.text is not None and n.text.strip()]
    assert mixed.fast_collect_text() == expected_all
    assert "note" in expected_all and "some data" in expected_all and "t" in expected_all


def test_cross_document_append_keeps_inherited_namespaces_natively():
    src = P.fromstring(
        '<a xmlns:p="urn:p" xmlns="urn:d" xmlns:q="urn:q"><b xmlns:q="urn:q2" p:x="1"><q:c/></b></a>'
    )
    dst = P.fromstring('<out/>')
    child = src[0]
    dst.append(child)
    out = P.tostring(dst, encoding="unicode")
    # Inherited bindings are redeclared on the moved element; its own q binding wins.
    assert 'xmlns:q="urn:q2"' in out and 'xmlns:q="urn:q"' not in out
    assert 'xmlns:p="urn:p"' in out and 'xmlns="urn:d"' in out
    assert '<q:c/>' in out and 'p:x="1"' in out
    import copy
    clone = copy.deepcopy(dst[0])
    assert P.tostring(clone, encoding="unicode") == P.tostring(dst[0], encoding="unicode")


def test_document_bytes_serializer_and_fragment_prepend():
    import pyuppsala
    doc = pyuppsala.Document('<!DOCTYPE r><r a="1"><k/>tail</r>')
    s = doc.to_xml_with_options(include_doctype=True)
    assert doc.to_xml_bytes_with_options(include_doctype=True) == s.encode("utf-8")
    root = P.fromstring('<r><k/></r>')
    native = P.native_document(root)
    native._prepend_fragment_xml('<ds:Signature xmlns:ds="urn:ds"><ds:V>1</ds:V></ds:Signature>')
    assert P.tostring(root, encoding="unicode") == (
        '<r><ds:Signature xmlns:ds="urn:ds"><ds:V>1</ds:V></ds:Signature><k/></r>'
    )
    assert root[0].tag == "{urn:ds}Signature"
    with pytest.raises(Exception):
        native._prepend_fragment_xml('<not-xml')


def test_elementpath_predicate_only_paths_fallback():
    """Predicate-only paths (`[@id]`, `./[@id]`, `.//[@id]`) and dot steps must
    delegate to ElementPath instead of treating an empty tag as a local name."""
    xml = '<root id="r"><child id="c1">one</child><child>two</child></root>'
    root = P.fromstring(xml)

    # Context-element predicate-only queries (`[@id]`, `[@id='r']`, `./[@id]`)
    # must match the context element via ElementPath; verify parity with lxml.
    if HAS_LXML:
        lroot = L.fromstring(xml)
        for path in ("[@id]", "[@id='r']", "[@id='missing']", "./[@id]"):
            p_find = root.find(path)
            l_find = lroot.find(path)
            assert (p_find.tag if p_find is not None else None) == (
                l_find.tag if l_find is not None else None
            ), f"find({path!r}) mismatch"
            assert [e.tag for e in root.findall(path)] == [
                e.tag for e in lroot.findall(path)
            ], f"findall({path!r}) mismatch"
            assert root.findtext(path) == lroot.findtext(path), f"findtext({path!r}) mismatch"
        with pytest.raises(SyntaxError):
            lroot.find(".//[@id]")

    # Explicit checks: `root.find("[@id]")` matches the context element via
    # ElementPath, not an empty-named child; `.//[@id]` raises SyntaxError.
    assert root.find("[@id]") is root
    assert root.find("[@id='r']") is root
    assert root.find("[@id='other']") is None
    assert root.findall("[@id]") == [root]
    assert root.find("./[@id]") is root
    with pytest.raises(SyntaxError):
        root.find(".//[@id]")
    assert root.find("child/..") is root
    assert root[0].find("./.") is root[0]


def test_elementpath_inequality_predicates_fallback():
    """Inequality predicates (`!=`) must delegate to ElementPath rather than
    searching for a literal attribute name ending with `!`."""
    import xml.etree.ElementTree as stdlib_et

    xml = (
        '<root xmlns:ns="urn:ns">'
        '<item status="active">a</item>'
        '<item status="disabled">b</item>'
        '<item status="pending">c</item>'
        '<ns:item status="disabled">d</ns:item>'
        '<ns:item status="active">e</ns:item>'
        "</root>"
    )
    root = P.fromstring(xml)
    sroot = stdlib_et.fromstring(xml)

    assert root.find("item[@status!='disabled']").text == "a"
    assert [e.text for e in root.findall("item[@status!='disabled']")] == ["a", "c"]
    assert root.findtext("item[@status!='disabled']") == "a"
    assert [e.text for e in root.findall(".//item[@status!='disabled']")] == ["a", "c"]
    assert [e.text for e in root.findall('{urn:ns}item[@status!="disabled"]')] == ["e"]
    assert root.find("item[@status!='active']").text == "b"

    for path in (
        "item[@status!='disabled']",
        ".//item[@status!='disabled']",
        '{urn:ns}item[@status!="disabled"]',
    ):
        assert [e.text for e in root.findall(path)] == [
            e.text for e in sroot.findall(path)
        ], f"findall({path!r}) mismatch vs stdlib ElementTree"


def test_iter_mid_iteration_compact_mutation():
    """Mutating a CompactTree document mid-iteration inside `Element.iter()`
    must rebuild the DFS stack and still visit all remaining elements."""
    tags = [f"child{i}" for i in range(24)]
    root = P.fromstring("<root>" + "".join(f"<{tag}>x</{tag}>" for tag in tags) + "</root>")
    visited = []
    for el in root.iter():
        visited.append(el.tag)
        if el.tag == tags[0]:
            el.text = None
    assert visited == ["root", *tags]


def test_deepcopy_mutated_compact_doc_preserves_mut_gen():
    """`copy.deepcopy()` / `copy.copy()` on a mutated compact root must preserve
    `mut_gen` so `_raw_source_bytes()` returns `None` instead of stale original XML."""
    import copy

    raw = b"<r/>"
    root = P.fromstring(raw)
    assert root._holder.doc._raw_source_bytes() == raw

    # Unmutated copy still preserves the zero-copy raw source fast path.
    unmutated_copy = copy.deepcopy(root)
    assert unmutated_copy._holder.doc._raw_source_bytes() == raw

    # Append a foreign element (keeps CompactTree representation while incrementing mut_gen).
    root.append(P.Element("x"))
    assert root._holder.doc._raw_source_bytes() is None

    deep_cloned = copy.deepcopy(root)
    shallow_cloned = copy.copy(root)
    assert deep_cloned._holder.doc._raw_source_bytes() is None
    assert shallow_cloned._holder.doc._raw_source_bytes() is None
    assert P.tostring(deep_cloned) == b"<r><x/></r>"
    assert P.tostring(shallow_cloned) == b"<r><x/></r>"

    # Mutating the clone does not affect the original (COW isolation intact).
    deep_cloned.append(P.Element("y"))
    assert P.tostring(deep_cloned) == b"<r><x/><y/></r>"
    assert P.tostring(root) == b"<r><x/></r>"


def test_element_read_across_contended_gil_release_keeps_holder_alive(wait_for_contention):
    """Releasing the GIL while waiting on a contended `DocLock` must keep an
    owned `DocHolderBase` reference and matching `node_id` pinned so replacing
    `el._holder` from another thread cannot free the holder out from under an
    in-flight getter/query."""
    import copy
    import gc
    import threading
    import weakref

    operations = [
        ("tag", lambda e: e.tag, "{urn:t}item"),
        ("text", lambda e: e.text, "hello"),
        ("get", lambda e: e.get("k"), "v"),
        ("keys", lambda e: e.keys(), ["k"]),
        ("values", lambda e: e.values(), ["v"]),
        ("items", lambda e: e.items(), [("k", "v")]),
        ("nsmap", lambda e: e.nsmap, {"ns": "urn:t"}),
        ("prefix", lambda e: e.prefix, "ns"),
        ("len", lambda e: len(e), 1),
        ("find", lambda e: e.find("sub").tag, "sub"),
        ("findall", lambda e: [c.tag for c in e.findall("sub")], ["sub"]),
        ("findtext", lambda e: e.findtext("sub"), "world"),
        ("getitem", lambda e: e[0].tag, "sub"),
        ("slice", lambda e: [c.tag for c in e[:]], ["sub"]),
        ("iter_children", lambda e: [c.tag for c in e], ["sub"]),
        ("iter", lambda e: [c.tag for c in e.iter("sub")], ["sub"]),
        (
            "deepcopy",
            lambda e: P.tostring(copy.deepcopy(e)),
            b'<ns:item xmlns:ns="urn:t" k="v">hello<sub>world</sub></ns:item>',
        ),
    ]

    for name, op, expected in operations:
        el = P.fromstring(b'<ns:item xmlns:ns="urn:t" k="v">hello<sub>world</sub></ns:item>')
        other = P.fromstring(b"<other><different/></other>")
        doc = el._holder.doc
        old_holder_ref = weakref.ref(el._holder)

        in_stream = threading.Event()
        holder_swapped = threading.Event()
        holder_alive_while_waiting = []
        reader_result = []
        errors = []

        def streamer():
            first = True

            def sink(_chunk):
                nonlocal first
                if not first:
                    return
                first = False
                in_stream.set()
                # Wait until the writer installs WRITER_WAITING and the reader
                # blocks inside read_gil (releasing the GIL).
                wait_for_contention(doc, 3)
                # Replace el's holder & id while reader is waiting in read_gil.
                el._holder = other._holder
                el._id = other._id
                gc.collect()
                # Because the waiting reader retains an owned Py<DocHolderBase>,
                # the old holder MUST still be alive while reader is in flight.
                holder_alive_while_waiting.append(old_holder_ref() is not None)
                holder_swapped.set()

            try:
                doc._stream_c14n(sink)
            except BaseException as exc:
                errors.append((name, "streamer", exc))

        def writer():
            try:
                assert in_stream.wait(timeout=5.0)
                doc.create_element("contend")
            except BaseException as exc:
                errors.append((name, "writer", exc))

        def reader():
            try:
                assert in_stream.wait(timeout=5.0)
                wait_for_contention(doc, 2)
                reader_result.append(op(el))
            except BaseException as exc:
                errors.append((name, "reader", exc))

        t_stream = threading.Thread(target=streamer)
        t_write = threading.Thread(target=writer)
        t_read = threading.Thread(target=reader)
        t_stream.start()
        t_write.start()
        t_read.start()

        for t in (t_stream, t_write, t_read):
            t.join(timeout=10.0)
            assert not t.is_alive(), f"deadlock in {name}"

        assert not errors, f"errors in {name}: {errors!r}"
        assert holder_swapped.is_set(), f"swap never ran in {name}"
        assert holder_alive_while_waiting == [True], (
            f"old holder was freed while {name} was waiting in read_gil"
        )
        assert reader_result == [expected], f"unexpected result for {name}: {reader_result!r}"
        # After reader finishes, the old holder can be collected cleanly.
        reader_result.clear()
        del doc
        gc.collect()
        assert old_holder_ref() is None, f"old holder leaked in {name}"


def test_concurrent_move_while_reading_and_streaming():
    """Moving detached elements across documents via `dst.append(el)` while
    other threads read `el.tag`/`el.nsmap`/`el.find` and stream must never
    crash or corrupt element state."""
    import threading

    errors = []
    for _ in range(25):
        el = P.fromstring(b'<ns:item xmlns:ns="urn:t" k="v">hello<sub>world</sub></ns:item>')
        dst = P.Element("dst")
        src_doc = el._holder.doc
        ready = threading.Barrier(3)

        def streamer():
            try:
                ready.wait(timeout=5.0)
                src_doc._stream_c14n(lambda _c: None)
            except BaseException as exc:
                errors.append(("streamer", exc))

        def mover():
            try:
                ready.wait(timeout=5.0)
                dst.append(el)
            except BaseException as exc:
                errors.append(("mover", exc))

        def reader():
            try:
                ready.wait(timeout=5.0)
                for _ in range(5):
                    assert el.tag == "{urn:t}item"
                    assert el.get("k") == "v"
                    assert el.nsmap.get("ns") == "urn:t"
                    assert el.findtext("sub") == "world"
            except BaseException as exc:
                errors.append(("reader", exc))

        threads = [
            threading.Thread(target=streamer),
            threading.Thread(target=mover),
            threading.Thread(target=reader),
        ]
        for t in threads:
            t.start()
        for t in threads:
            t.join(timeout=10.0)
            assert not t.is_alive(), "thread deadlocked during concurrent move + read"
    assert not errors, f"unexpected concurrent move/read errors: {errors!r}"


def test_gc_reentrant_mutation_during_gil_read_rejected():
    """GC callbacks or `__del__` finalizers triggered by Python allocations
    inside `items()`, `keys()`, `values()`, and `nsmap` must fail fast with
    `RuntimeError` if they attempt to mutate or start a detached operation on
    the borrowed document, while allowing reentrant reads and dead-proxy cleanup."""
    import gc
    import sys

    attrs_xml = " ".join(f'a{i}="val{i}"' for i in range(64))
    xml = f'<ns:root xmlns:ns="urn:t" {attrs_xml}><child/><dead1/><dead2/></ns:root>'.encode()
    expected_items = [(f"a{i}", f"val{i}") for i in range(64)]
    expected_keys = [f"a{i}" for i in range(64)]
    expected_values = [f"val{i}" for i in range(64)]
    # CPython < 3.12 runs cyclic GC synchronously inside `_PyObject_GC_Alloc`
    # (e.g. `PyTuple_New`, `PyList_New`, `PyDict_New`); CPython >= 3.12 defers
    # allocation-triggered GC to the bytecode eval breaker after C calls return.
    sync_alloc_gc = sys.version_info < (3, 12)

    old_threshold = gc.get_threshold()
    old_enabled = gc.isenabled()

    # 1. Reentrant clear() / detached op via gc.callbacks during items(), keys(),
    #    values(), and nsmap (both cache miss and cache hit) must raise RuntimeError
    #    while reentrant reads succeed and the outer operation returns intact data.
    #    Invoke the C methods/properties directly (no Python wrapper frame between
    #    `gc.set_threshold(1, 1, 1)` and entering Rust) so GC triggers inside the
    #    native allocation on CPython < 3.12.
    for name, expected in (
        ("items", expected_items),
        ("keys", expected_keys),
        ("values", expected_values),
        ("nsmap_miss", {"ns": "urn:t"}),
        ("nsmap_hit", {"ns": "urn:t"}),
    ):
        el = P.fromstring(xml)
        if name == "nsmap_hit":
            assert el.nsmap == {"ns": "urn:t"}

        seen = {
            "fired": False,
            "write_err": None,
            "detached_err": None,
            "read_tag": None,
            "read_attr": None,
        }

        def callback(phase, _info, target=el, bucket=seen):
            if phase != "start" or bucket["fired"]:
                return
            bucket["fired"] = True
            # Reentrant read on the same document must succeed.
            bucket["read_tag"] = target.tag
            bucket["read_attr"] = target.get("a0")
            # Reentrant mutation must fail fast with RuntimeError while borrowed.
            try:
                target.clear()
            except RuntimeError as exc:
                bucket["write_err"] = exc
            # Reentrant detached operation must fail fast while borrowed.
            try:
                target._holder.doc.to_xml()
            except RuntimeError as exc:
                bucket["detached_err"] = exc

        gc.collect()
        gc.callbacks.append(callback)
        gc.enable()
        gc.set_threshold(1, 1, 1)
        try:
            if name == "items":
                result = el.items()
            elif name == "keys":
                result = el.keys()
            elif name == "values":
                result = el.values()
            else:
                result = el.nsmap
        finally:
            gc.set_threshold(*old_threshold)
            if callback in gc.callbacks:
                gc.callbacks.remove(callback)
            if not old_enabled:
                gc.disable()

        assert result == expected, f"unexpected result for {name}"
        if sync_alloc_gc:
            assert seen["fired"], f"GC callback did not fire during {name}"
            assert seen["read_tag"] == "{urn:t}root", f"reentrant read tag failed in {name}"
            assert seen["read_attr"] == "val0", f"reentrant read attr failed in {name}"
            assert isinstance(seen["write_err"], RuntimeError), (
                f"expected RuntimeError on reentrant clear() during {name}, got {seen['write_err']!r}"
            )
            assert isinstance(seen["detached_err"], RuntimeError), (
                f"expected RuntimeError on reentrant detached op during {name}, got {seen['detached_err']!r}"
            )
            # Document and element remain intact and usable after the borrow drops.
            assert el.items() == expected_items
            assert el._holder.doc.to_xml().startswith("<ns:root")
        elif seen["fired"] and seen["write_err"] is not None:
            assert isinstance(seen["write_err"], RuntimeError)
            assert el.items() == expected_items
        else:
            # On CPython >= 3.12, eval-breaker GC runs after the C call returns;
            # either way the document must remain valid and usable afterwards.
            assert el._holder.doc.to_xml().startswith("<ns:root")

    # 2. Reentrant clear() from a __del__ finalizer on a cyclic object collected
    #    during el.items() must also fail fast with RuntimeError, and collecting
    #    dead ElementBase proxies from the same document must succeed cleanly.
    el = P.fromstring(xml)
    finalizer_errors = []
    finalizer_ran = []

    class MutatingCycle:
        def __init__(self, target):
            self.target = target
            self.self_ref = self

        def __del__(self):
            finalizer_ran.append(True)
            try:
                self.target.clear()
            except RuntimeError as exc:
                finalizer_errors.append(exc)

    # Create cyclic garbage carrying both a __del__ mutator and dead child proxies
    # from the same document (whose ElementBase::drop mutates HolderState).
    dead_proxies = [el[1], el[2]]
    dead_cycle = [dead_proxies]
    dead_cycle.append(dead_cycle)
    del dead_proxies, dead_cycle

    MutatingCycle(el)

    gc.enable()
    gc.set_threshold(1, 1, 1)
    try:
        items = el.items()
        nsmap = el.nsmap
    finally:
        gc.set_threshold(*old_threshold)
        if not old_enabled:
            gc.disable()

    assert items == expected_items
    assert nsmap == {"ns": "urn:t"}
    if sync_alloc_gc:
        assert len(finalizer_errors) == 1
        assert isinstance(finalizer_errors[0], RuntimeError)
        assert el.items() == expected_items
    elif finalizer_errors:
        assert isinstance(finalizer_errors[0], RuntimeError)
    # After items() returns, clear() works normally again.
    el.clear()
    assert el.items() == []
    assert len(el) == 0


# ---------------------------------------------------------------------------
# Compact construction, streaming write_file, bulk copy/clone, and scan helpers
# ---------------------------------------------------------------------------


def test_element_with_nsmap_and_attrib_validation():
    root = P.Element(
        "{urn:md}EntitiesDescriptor",
        {"Name": "test"},
        nsmap={"md": "urn:md", "ds": "urn:ds"},
        ID="root1",
    )
    assert root.tag == "{urn:md}EntitiesDescriptor"
    assert root.nsmap == {"md": "urn:md", "ds": "urn:ds"}
    assert root.get("Name") == "test"
    assert root.get("ID") == "root1"
    out = P.tostring(root, encoding="unicode")
    assert 'xmlns:md="urn:md"' in out
    assert 'xmlns:ds="urn:ds"' in out
    assert 'Name="test"' in out
    assert 'ID="root1"' in out

    # Reserved prefix / namespace declarations must still be rejected on the compact fast path.
    with pytest.raises(ValueError):
        P.Element("root", nsmap={"xmlns": "urn:bad"})
    with pytest.raises(ValueError):
        P.Element("root", nsmap={"xml": "urn:not-xml"})
    with pytest.raises(ValueError):
        P.Element("root", nsmap={"p": "http://www.w3.org/XML/1998/namespace"})
    with pytest.raises(ValueError):
        P.Element("root", nsmap={"p": "http://www.w3.org/2000/xmlns/"})


def test_write_file_matches_tostring(tmp_path):
    root = P.fromstring(
        '<root xmlns:ns="urn:test"><ns:item id="1">caf\u00e9</ns:item><empty/></root>'
    )
    tree = P.ElementTree(root)

    # Compact UTF-8 and ASCII (default) paths
    p_ascii = tmp_path / "ascii.xml"
    P.write_file(root, p_ascii)
    assert p_ascii.read_bytes() == P.tostring(root)

    p_utf8 = tmp_path / "utf8.xml"
    P.write_file(root, str(p_utf8), encoding="utf-8", xml_declaration=True)
    assert p_utf8.read_bytes() == P.tostring(root, encoding="utf-8", xml_declaration=True)

    # Bytes path and pretty_print + doctype
    p_pretty = tmp_path / "pretty.xml"
    P.write_file(
        tree,
        os.fsencode(p_pretty),
        encoding="utf-8",
        xml_declaration=True,
        pretty_print=True,
        doctype="<!DOCTYPE root>",
    )
    assert p_pretty.read_bytes() == P.tostring(
        tree,
        encoding="utf-8",
        xml_declaration=True,
        pretty_print=True,
        doctype="<!DOCTYPE root>",
    )

    # Non-UTF8 / unicode fallback paths
    p_latin1 = tmp_path / "latin1.xml"
    P.write_file(root, p_latin1, encoding="iso-8859-1")
    assert p_latin1.read_bytes() == P.tostring(root, encoding="iso-8859-1")

    p_uni = tmp_path / "unicode.xml"
    P.write_file(root, p_uni, encoding="unicode")
    assert p_uni.read_text(encoding="utf-8") == P.tostring(root, encoding="unicode")

    # Bare child under default namespace falls back without corrupting output
    ns_root = P.Element("{urn:def}root", nsmap={None: "urn:def"})
    ns_root.append(P.Element("bare"))
    p_def = tmp_path / "default_ns.xml"
    P.write_file(ns_root, p_def, encoding="utf-8")
    assert p_def.read_bytes() == P.tostring(ns_root, encoding="utf-8")

    # Missing parent directory raises OSError
    with pytest.raises(OSError):
        P.write_file(root, tmp_path / "missing_dir" / "out.xml")


def test_extend_copies_cross_doc_and_same_doc():
    dst = P.Element("{urn:md}EntitiesDescriptor", nsmap={"md": "urn:md"})
    src1 = P.fromstring(
        '<md:EntitiesDescriptor xmlns:md="urn:md" xmlns:ext="urn:ext">'
        '<md:EntityDescriptor entityID="https://a.example"><ext:Info>A</ext:Info></md:EntityDescriptor>'
        '<md:EntityDescriptor entityID="https://b.example"><ext:Info>B</ext:Info></md:EntityDescriptor>'
        "</md:EntitiesDescriptor>"
    )
    src2 = P.fromstring(
        '<md:EntityDescriptor xmlns:md="urn:md" entityID="https://c.example"/>'
    )

    dst.extend_copies([src1[0], src1[1], src2])
    assert len(dst) == 3
    assert [e.get("entityID") for e in dst] == [
        "https://a.example",
        "https://b.example",
        "https://c.example",
    ]
    # Sources remain attached and untouched.
    assert len(src1) == 2
    assert src1[0].getparent() is src1
    assert src2.get("entityID") == "https://c.example"
    # Inherited namespace urn:ext was preserved on imported elements.
    out = P.tostring(dst, encoding="unicode")
    assert "urn:ext" in out
    assert "<ext:Info>A</ext:Info>" in out

    # Same-document copy including Comment/PI does not panic or detach source.
    c = P.Comment("note")
    dst.append(c)
    dst.extend_copies([dst[0], c])
    assert len(dst) == 6
    assert dst[4].get("entityID") == "https://a.example"
    assert dst[5].text == "note"

    # Empty iterable is a no-op; non-Element raises TypeError.
    dst.extend_copies([])
    assert len(dst) == 6
    with pytest.raises(TypeError):
        dst.extend_copies(["not-an-element"])


def test_clone_matching_elements_serial_and_parallel():
    items = "".join(
        f'<md:EntityDescriptor entityID="https://e{i}.example">'
        f"<ext:Tag>{i}</ext:Tag></md:EntityDescriptor>"
        for i in range(40)
    )
    root = P.fromstring(
        f'<md:EntitiesDescriptor xmlns:md="urn:md" xmlns:ext="urn:ext">'
        f"{items}</md:EntitiesDescriptor>"
    )
    cloned = root.clone_matching_elements("{urn:md}EntityDescriptor")
    assert len(cloned) == 40
    assert [e.get("entityID") for e in cloned] == [f"https://e{i}.example" for i in range(40)]
    # Each clone is an independent document retaining inherited namespaces.
    assert cloned[0].getparent() is None
    assert "urn:ext" in P.tostring(cloned[0], encoding="unicode")
    cloned[0].set("entityID", "changed")
    assert root[0].get("entityID") == "https://e0.example"

    # Empty match returns empty list.
    assert root.clone_matching_elements("{urn:md}Missing") == []


def test_fast_has_any_match_and_all_namespace_uris():
    root = P.fromstring(
        '<md:EntitiesDescriptor xmlns:md="urn:md" xmlns:outer="urn:outer">'
        '<md:EntityDescriptor xmlns:inner="urn:inner" entityID="e1">'
        "<md:Label>   </md:Label>"
        "<md:Filled>ok</md:Filled>"
        "</md:EntityDescriptor>"
        "</md:EntitiesDescriptor>"
    )
    entity = root[0]
    assert root.fast_has_any_match(["{urn:md}Filled"], [], [], False) is True
    assert root.fast_has_any_match(["{urn:md}Missing"], [], [], False) is False
    assert root.fast_has_any_match([], ["entityID"], [], False) is True
    assert root.fast_has_any_match([], ["missingAttr"], [], False) is False
    assert root.fast_has_any_match([], [], ["{urn:md}Label"], False) is True
    assert root.fast_has_any_match([], [], ["{urn:md}Filled"], False) is False
    assert root.fast_has_any_match([], [], [], True) is False

    pi_root = P.fromstring("<root><?target data?><child/></root>")
    assert pi_root.fast_has_any_match([], [], [], True) is True

    # all_namespace_uris includes ancestor in-scope bindings + descendant decls.
    assert set(root.all_namespace_uris()) == {"urn:md", "urn:outer", "urn:inner"}
    assert set(entity.all_namespace_uris()) == {"urn:md", "urn:outer", "urn:inner"}


def test_xmlschema_lenient_applies_to_schema_defaults():
    schema_xml = (
        '<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema">'
        '<xs:element name="url" type="xs:anyURI" default="https://example.org/with space"/>'
        "</xs:schema>"
    )
    schema_root = P.fromstring(schema_xml)
    with pytest.raises(P.XMLSchemaParseError):
        P.XMLSchema(schema_root)
    lenient_schema = P.XMLSchema(schema_root, lenient=True)
    assert lenient_schema.validate(P.fromstring("<url/>")) is True
    assert lenient_schema.validate(P.fromstring("<url>https://example.org/a b</url>")) is True


def test_extend_copies_preserves_tails_cross_doc_and_same_doc():
    # Cross-document: plain text tail and CDATA+text tail.
    src = P.fromstring("<r><a/>tail-a<b/>tail-b</r>")
    dst = P.Element("out")
    dst.extend_copies([src[0], src[1]])
    assert P.tostring(dst, encoding="unicode") == "<out><a/>tail-a<b/>tail-b</out>"
    assert dst[0].tail == "tail-a"
    assert dst[1].tail == "tail-b"
    # Source tails must remain intact.
    assert P.tostring(src, encoding="unicode") == "<r><a/>tail-a<b/>tail-b</r>"

    cdata_parser = P.XMLParser(strip_cdata=False)
    src_cd = P.fromstring("<r><a/><![CDATA[cd]]>after<b/></r>", parser=cdata_parser)
    dst_cd = P.Element("out")
    dst_cd.extend_copies([src_cd[0]])
    assert dst_cd[0].tail == "cdafter"
    assert src_cd[0].tail == "cdafter"

    # Same-document + mixed batch also preserves tails without detaching source.
    same = P.fromstring("<r><a/>t1<b/>t2</r>")
    extra = P.fromstring("<x><c/>t3</x>")
    same.extend_copies([same[0], extra[0]])
    assert P.tostring(same, encoding="unicode") == "<r><a/>t1<b/>t2<a/>t1<c/>t3</r>"
    assert extra[0].tail == "t3"


def test_extend_copies_snapshots_after_generator_iteration():
    outer = P.Element("outer")
    dst = P.Element("dst")
    src1_root = P.fromstring('<r xmlns:ns="urn:s1"><ns:a/>tail1</r>')
    src1 = src1_root[0]
    src2_root = P.fromstring("<r><b/>tail2</r>")
    src2 = src2_root[0]
    other = P.Element("other")

    def mutating_gen():
        yield src1
        # Move destination into a new document and move previously yielded src1.
        outer.append(dst)
        other.append(src1)
        yield src2

    dst.extend_copies(mutating_gen())
    assert outer[0] is dst
    assert len(dst) == 2
    assert dst[0].tag == "{urn:s1}a"
    assert dst[0].tail == "tail1"
    assert dst[1].tag == "b"
    assert dst[1].tail == "tail2"
    assert len(other) == 1
    assert other[0] is src1


def test_extend_copies_canonical_lock_order_under_contention():
    import threading
    import time

    def wait_for_contention(doc, min_detached):
        deadline = time.monotonic() + 5.0
        while time.monotonic() < deadline:
            writer_waiting, detached = doc._lock_contention_state()
            if writer_waiting and detached >= min_detached:
                return
            time.sleep(0.001)
        raise AssertionError(
            f"timed out waiting for contention: {doc._lock_contention_state()!r}"
        )

    # Run in both directions between two distinct documents so one direction is
    # guaranteed to have addr(src) < addr(dst).
    doc_a = P.fromstring('<a_root><item id="1"/>t1</a_root>')
    doc_b = P.fromstring('<b_root><item id="2"/>t2</b_root>')

    for src_root, dst_root in ((doc_a, doc_b), (doc_b, doc_a)):
        src_doc = P.native_document(src_root)
        dst_doc = P.native_document(dst_root)
        # Capture the source child before starting contention threads so
        # indexing does not block behind the queued writer before extend_copies.
        src_child = src_root[0]
        in_stream = threading.Event()
        release_stream = threading.Event()
        errors = []

        def hold_reader():
            def sink(_chunk):
                if not in_stream.is_set():
                    in_stream.set()
                    release_stream.wait(timeout=5.0)

            try:
                src_doc._stream_c14n(sink)
            except BaseException as exc:
                errors.append(("reader", exc))

        def contend_writer():
            try:
                src_doc.create_element("contend")
            except BaseException as exc:
                errors.append(("writer", exc))

        def run_extend_copies():
            try:
                dst_root.extend_copies([src_child])
            except BaseException as exc:
                errors.append(("extend_copies", exc))

        t_reader = threading.Thread(target=hold_reader)
        t_reader.start()
        assert in_stream.wait(timeout=5.0)

        # Queue a waiting writer so new readers on src_doc must block on the Condvar.
        t_writer = threading.Thread(target=contend_writer)
        t_writer.start()
        wait_for_contention(src_doc, 2)

        t_copy = threading.Thread(target=run_extend_copies)
        t_copy.start()
        # Wait until extend_copies has entered detached state on both src_doc and dst_doc.
        wait_for_contention(src_doc, 3)
        deadline = time.monotonic() + 5.0
        while time.monotonic() < deadline:
            if dst_doc._lock_contention_state()[1] >= 1:
                break
            time.sleep(0.001)
        else:
            raise AssertionError(
                f"timed out waiting for dst_doc detached state: {dst_doc._lock_contention_state()!r}"
            )

        release_stream.set()
        for t in (t_reader, t_writer, t_copy):
            t.join(timeout=10.0)
            assert not t.is_alive(), "thread deadlocked in extend_copies"

        assert not errors, f"unexpected contention errors: {errors!r}"

    assert len(doc_b) == 2
    assert doc_b[1].get("id") == "1"
    assert doc_b[1].tail == "t1"
    assert len(doc_a) == 2
    assert doc_a[1].get("id") == "2"
    assert doc_a[-1].tail == "t2"


def test_write_file_unicode_preserves_lf_newlines(tmp_path, monkeypatch):
    import builtins

    root = P.fromstring("<root><a>line1\nline2</a><b/></root>")
    out_path = tmp_path / "unicode_lf.xml"

    open_kwargs = []
    real_open = builtins.open

    def spy_open(file, *args, **kwargs):
        open_kwargs.append(kwargs)
        return real_open(file, *args, **kwargs)

    monkeypatch.setattr(builtins, "open", spy_open)
    P.write_file(root, out_path, encoding="unicode", pretty_print=True)
    monkeypatch.undo()

    assert any(kw.get("newline") == "" for kw in open_kwargs)
    expected = P.tostring(root, encoding="unicode", pretty_print=True).encode("utf-8")
    assert out_path.read_bytes() == expected
    assert b"\r\n" not in out_path.read_bytes()


def test_write_file_pretty_print_streaming_edge_cases(tmp_path):
    # Single self-closing element (does not end with '\n' before trailing newline append)
    empty = P.fromstring("<empty/>")
    p_empty = tmp_path / "empty_pretty.xml"
    P.write_file(empty, p_empty, encoding="utf-8", pretty_print=True)
    assert p_empty.read_bytes() == P.tostring(empty, encoding="utf-8", pretty_print=True)
    assert p_empty.read_bytes().endswith(b"\n")

    # Multi-level element with non-ASCII chars in ASCII mode (charrefs) and UTF-8 mode
    nested = P.fromstring(
        '<root xmlns:ns="urn:t"><ns:a k="v">caf\u00e9</ns:a><ns:b><ns:c/></ns:b></root>'
    )
    for enc, decl in ((None, False), ("ascii", True), ("utf-8", True)):
        out = tmp_path / f"nested_{enc}_{decl}.xml"
        P.write_file(nested, out, encoding=enc, xml_declaration=decl, pretty_print=True)
        assert out.read_bytes() == P.tostring(
            nested, encoding=enc, xml_declaration=decl, pretty_print=True
        )


def test_cleanup_namespaces_consolidates_and_prunes():
    import copy

    src = P.fromstring(
        '<EntitiesDescriptor xmlns="urn:oasis:names:tc:SAML:2.0:metadata">'
        '<ns0:EntityDescriptor xmlns:ns0="urn:oasis:names:tc:SAML:2.0:metadata"'
        ' xmlns:ns1="urn:oasis:names:tc:SAML:metadata:rpi"'
        ' xmlns:xs="http://www.w3.org/2001/XMLSchema"'
        ' xmlns:xsd="http://www.w3.org/2001/XMLSchema"'
        ' xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"'
        ' entityID="https://sp.example.org/sp">'
        '<ns0:Extensions><ns1:RegistrationInfo registrationAuthority="https://fed.example.org/"/>'
        '<ns0:Attr xsi:type="xs:string">v</ns0:Attr></ns0:Extensions>'
        '<ns0:ContactPerson xmlns:remd="http://refeds.org/metadata" remd:type="sec"/>'
        '</ns0:EntityDescriptor></EntitiesDescriptor>'
    )
    nsmap = {
        "md": "urn:oasis:names:tc:SAML:2.0:metadata",
        "mdrpi": "urn:oasis:names:tc:SAML:metadata:rpi",
        "xs": "http://www.w3.org/2001/XMLSchema",
        "xsi": "http://www.w3.org/2001/XMLSchema-instance",
        "unused": "urn:example:unused",
    }
    nsmap.update(src[0].nsmap)
    agg = P.Element("{urn:oasis:names:tc:SAML:2.0:metadata}EntitiesDescriptor", nsmap=nsmap)
    agg.extend([copy.deepcopy(src[0])])

    # Hold live proxies across cleanup to verify cache invalidation.
    ent = agg[0]
    assert ent.prefix == "ns0"
    assert "unused" in agg.nsmap

    P.cleanup_namespaces(agg, keep_ns_prefixes={"xs"})

    assert ent.prefix == "md"
    assert agg.nsmap == {
        "md": "urn:oasis:names:tc:SAML:2.0:metadata",
        "mdrpi": "urn:oasis:names:tc:SAML:metadata:rpi",
        "xs": "http://www.w3.org/2001/XMLSchema",
        "xsi": "http://www.w3.org/2001/XMLSchema-instance",
    }
    out = P.tostring(agg, encoding="unicode")
    assert "ns0" not in out and "ns1" not in out and "xsd" not in out and "unused" not in out
    assert "<md:EntityDescriptor " in out
    assert "<mdrpi:RegistrationInfo " in out
    assert '<md:ContactPerson xmlns:remd="http://refeds.org/metadata" remd:type="sec"/>' in out


def test_cleanup_namespaces_element_tree_top_nsmap_and_errors():
    root = P.fromstring('<ns0:root xmlns:ns0="urn:a"><ns0:child/></ns0:root>')
    tree = P.ElementTree(root)
    P.cleanup_namespaces(tree, top_nsmap={"a": "urn:a", "k": "urn:k"}, keep_ns_prefixes=["k"])
    assert P.tostring(root, encoding="unicode") == (
        '<a:root xmlns:a="urn:a" xmlns:k="urn:k"><a:child/></a:root>'
    )
    assert root.prefix == "a"
    assert root[0].prefix == "a"

    # Empty ElementTree and Comment/PI nodes are no-ops.
    P.cleanup_namespaces(P.ElementTree())
    P.cleanup_namespaces(P.Comment("hi"))

    with pytest.raises(TypeError):
        P.cleanup_namespaces("not an element")
    with pytest.raises(ValueError):
        P.cleanup_namespaces(root, top_nsmap={"xmlns": "urn:bad"})
    with pytest.raises(ValueError):
        P.cleanup_namespaces(root, top_nsmap={"bad prefix": "urn:bad"})
    with pytest.raises(TypeError):
        P.cleanup_namespaces(root, top_nsmap={123: "urn:bad"})
    with pytest.raises(TypeError):
        P.cleanup_namespaces(root, keep_ns_prefixes=[123])


def test_document_remove_and_cleanup_namespaces():
    import pyuppsala

    doc = pyuppsala.Document(
        '<md:Root xmlns:md="urn:md" xmlns:unused="urn:u"><ns0:C xmlns:ns0="urn:md"/></md:Root>'
    )
    root = doc.document_element
    assert doc.remove_namespace_declaration(root, "unused") is True
    assert doc.remove_namespace_declaration(root, "unused") is False
    doc.cleanup_namespaces()
    assert doc.to_xml() == '<md:Root xmlns:md="urn:md"><md:C/></md:Root>'


def test_cleanup_namespaces_attached_subtrees_and_isolation():
    import pyuppsala

    xml = (
        '<a:outer xmlns:a="urn:a" xmlns:s="urn:outer-s" xmlns:unused_anc="urn:unused-anc">'
        '<target xmlns:unused_sub="urn:unused-sub" xmlns:s="urn:inner-s" xmlns:dup="urn:a">'
        '<dup:item dup:k="1" s:attr="2"/>'
        '<shadow xmlns:s="urn:unused-shadow"><q:leaf xmlns:q="urn:inner-s"/></shadow>'
        '</target>'
        '<sib xmlns:unused_sib="urn:unused-sib">'
        '<dup_sib:other xmlns:dup_sib="urn:a" dup_sib:v="3"/>'
        '</sib>'
        '</a:outer>'
    )
    expected = (
        '<a:outer xmlns:a="urn:a" xmlns:s="urn:outer-s" xmlns:unused_anc="urn:unused-anc">'
        '<target xmlns:s="urn:inner-s">'
        '<a:item a:k="1" s:attr="2"/>'
        '<shadow><s:leaf/></shadow>'
        '</target>'
        '<sib xmlns:unused_sib="urn:unused-sib">'
        '<dup_sib:other xmlns:dup_sib="urn:a" dup_sib:v="3"/>'
        '</sib>'
        '</a:outer>'
    )

    def expanded_snapshot(el):
        return (
            el.tag,
            sorted(el.attrib.items()),
            [expanded_snapshot(c) for c in el],
        )

    orig_snap = expanded_snapshot(P.fromstring(xml))

    # 1. etree.cleanup_namespaces(child)
    root_el = P.fromstring(xml)
    target_el = root_el[0]
    sib_el = root_el[1]
    P.cleanup_namespaces(target_el)
    out_el = P.tostring(root_el, encoding="unicode")
    assert out_el == expected
    assert "unused_anc" in root_el.nsmap
    assert "unused_sib" in sib_el.nsmap
    assert sib_el[0].prefix == "dup_sib"
    assert target_el[0].prefix == "a"
    assert expanded_snapshot(P.fromstring(out_el)) == orig_snap

    # 2. etree.cleanup_namespaces(ElementTree(child))
    root_tree = P.fromstring(xml)
    P.cleanup_namespaces(P.ElementTree(root_tree[0]))
    out_tree = P.tostring(root_tree, encoding="unicode")
    assert out_tree == expected
    assert expanded_snapshot(P.fromstring(out_tree)) == orig_snap

    # 3. Document.cleanup_namespaces(root=child)
    doc = pyuppsala.Document(xml)
    doc_outer = doc.document_element
    doc_target = doc_outer.children[0]
    doc.cleanup_namespaces(root=doc_target)
    out_doc = doc.to_xml()
    assert out_doc == expected
    assert expanded_snapshot(P.fromstring(out_doc)) == orig_snap
