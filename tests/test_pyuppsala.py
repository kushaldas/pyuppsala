"""Comprehensive tests for pyuppsala — Python bindings for the Uppsala XML library."""

import pytest
import pyuppsala
from pyuppsala import (
    Document,
    Node,
    QName,
    Attribute,
    XPathEvaluator,
    XsdValidator,
    ValidationError,
    XmlWriter,
    XsdRegex,
    parse,
    parse_bytes,
    XmlParseError,
    XmlWellFormednessError,
    XmlNamespaceError,
    XPathError,
    XsdValidationError,
)


# ============================================================================
# Module-level functions
# ============================================================================


class TestParse:
    def test_parse_simple(self):
        doc = parse("<root/>")
        assert doc is not None
        assert doc.document_element is not None

    def test_parse_with_content(self):
        doc = parse("<root><child>text</child></root>")
        el = doc.document_element
        assert el.tag.local_name == "root"

    def test_parse_invalid_xml(self):
        with pytest.raises(XmlParseError):
            parse("<root>")

    def test_parse_empty_string(self):
        with pytest.raises((XmlParseError, XmlWellFormednessError)):
            parse("")

    def test_parse_bytes_utf8(self):
        data = b"<root>hello</root>"
        doc = parse_bytes(data)
        assert doc.document_element.text_content == "hello"

    def test_parse_bytes_utf16_le(self):
        xml = '<?xml version="1.0" encoding="UTF-16"?><root>ok</root>'
        data = b"\xff\xfe" + xml.encode("utf-16-le")
        doc = parse_bytes(data)
        assert doc.document_element.text_content == "ok"

    def test_parse_bytes_utf16_be(self):
        xml = '<?xml version="1.0" encoding="UTF-16"?><root>ok</root>'
        data = b"\xfe\xff" + xml.encode("utf-16-be")
        doc = parse_bytes(data)
        assert doc.document_element.text_content == "ok"


# ============================================================================
# Document
# ============================================================================


class TestDocument:
    def test_owned_xml_replacement_preserves_root_and_detaches_descendants(self):
        doc = parse("<old><child/></old>")
        old_root = doc.document_element
        old_child = old_root.children[0]

        doc._replace_xml("<new><value>42</value></new>")

        assert doc.to_xml() == "<new><value>42</value></new>"
        assert old_root.node_id == doc.document_element.node_id
        assert old_root.tag.local_name == "new"
        assert old_root.parent.kind == "document"
        assert old_child.parent is None
        assert doc.input_text == "<old><child/></old>"

    def test_owned_xml_replacement_round_trips_doctype(self):
        doc = parse('<!DOCTYPE root SYSTEM "r.dtd"><root/>')
        old_root = doc.document_element
        outbound = doc.to_xml_with_options(include_doctype=True)
        replacement = outbound.replace("<root/>", "<root><Signature/></root>")

        doc._replace_xml(replacement)

        assert doc.document_element.node_id == old_root.node_id
        assert doc.doctype == '<!DOCTYPE root SYSTEM "r.dtd">'
        assert doc.to_xml_with_options(include_doctype=True) == replacement

    def test_owned_xml_replacement_rejects_dropped_doctype(self):
        original = '<!DOCTYPE root SYSTEM "r.dtd"><root/>'
        doc = parse(original)

        with pytest.raises(ValueError, match="include_doctype=True"):
            doc._replace_xml(doc.to_xml())

        assert doc.to_xml_with_options(include_doctype=True) == original

    def test_empty_document(self):
        doc = Document.empty()
        assert doc.document_element is None
        assert doc.root is not None

    def test_root_is_document_node(self):
        doc = parse("<root/>")
        assert doc.root.kind == "document"

    def test_document_element(self):
        doc = parse("<root/>")
        el = doc.document_element
        assert el is not None
        assert el.kind == "element"
        assert el.tag.local_name == "root"

    def test_repr(self):
        doc = parse("<root/>")
        assert "root" in repr(doc)

    def test_str_serialization(self):
        doc = parse("<root/>")
        assert str(doc) == "<root/>"

    def test_bool(self):
        doc = parse("<root/>")
        assert bool(doc) is True

    def test_get_elements_by_tag_name(self):
        doc = parse("<root><a/><b><a/></b></root>")
        nodes = doc.get_elements_by_tag_name("a")
        assert len(nodes) == 2

    def test_get_elements_by_tag_name_ns(self):
        doc = parse('<root xmlns:ns="urn:test"><ns:item/><item/></root>')
        nodes = doc.get_elements_by_tag_name_ns("urn:test", "item")
        assert len(nodes) == 1

    # -- Tree mutation --------------------------------------------------------

    def test_create_element(self):
        doc = Document.empty()
        root = doc.create_element("root")
        doc.append_child(doc.root, root)
        assert doc.document_element.tag.local_name == "root"

    def test_create_element_with_namespace(self):
        doc = Document.empty()
        el = doc.create_element("item", namespace_uri="urn:test", prefix="ns")
        assert el.tag.namespace_uri == "urn:test"
        assert el.tag.prefix == "ns"

    def test_create_element_rejects_invalid_names(self):
        # Native DOM builders are a public construction path, independent of
        # pyuppsala.etree, so they must enforce the same XML name boundary.
        doc = Document.empty()
        with pytest.raises(ValueError):
            doc.create_element('x/><evil attr="1"')
        with pytest.raises(ValueError):
            doc.create_element("item", namespace_uri="urn:test", prefix="bad prefix")

    def test_create_element_accepts_supplementary_plane_names(self):
        doc = Document.empty()
        local = "\U00010000name"
        prefix = "\U00010000p"
        el = doc.create_element(local, namespace_uri="urn:test", prefix=prefix)
        doc.set_namespace_declaration(el, prefix, "urn:test")
        doc.append_child(doc.root, el)

        assert doc.document_element.tag.local_name == local
        assert doc.document_element.tag.prefix == prefix
        assert "<%s:%s" % (prefix, local) in doc.to_xml()

    def test_create_text(self):
        doc = parse("<root/>")
        text = doc.create_text("hello")
        doc.append_child(doc.document_element, text)
        assert doc.document_element.text_content == "hello"

    def test_create_comment(self):
        doc = parse("<root/>")
        comment = doc.create_comment("a comment")
        doc.append_child(doc.document_element, comment)
        assert "<!--a comment-->" in doc.to_xml()

    def test_create_cdata(self):
        doc = parse("<root/>")
        cdata = doc.create_cdata("some <data>")
        doc.append_child(doc.document_element, cdata)
        assert "<![CDATA[some <data>]]>" in doc.to_xml()

    def test_create_processing_instruction(self):
        doc = parse("<root/>")
        pi = doc.create_processing_instruction("target", "data")
        doc.append_child(doc.document_element, pi)
        assert "<?target data?>" in doc.to_xml()

    def test_create_processing_instruction_no_data(self):
        doc = parse("<root/>")
        pi = doc.create_processing_instruction("target", None)
        doc.append_child(doc.document_element, pi)
        assert "<?target?>" in doc.to_xml()

    def test_create_processing_instruction_rejects_invalid_target(self):
        # PI targets are emitted verbatim by the serializer; whitespace would
        # split the target from injected data.
        doc = Document.empty()
        with pytest.raises(ValueError):
            doc.create_processing_instruction("bad target", "data")

    def test_set_namespace_declaration_rejects_invalid_prefix(self):
        # Namespace declaration prefixes become xmlns:prefix attributes during
        # serialization, so prefix validation closes another injection route.
        doc = parse("<root/>")
        with pytest.raises(ValueError):
            doc.set_namespace_declaration(
                doc.document_element,
                'p injected="1"',
                "urn:test",
            )

    XML_NS = "http://www.w3.org/XML/1998/namespace"
    XMLNS_NS = "http://www.w3.org/2000/xmlns/"

    def test_set_namespace_declaration_rejects_reserved(self):
        # The XML Namespaces spec reserves the xml/xmlns prefixes and their
        # namespaces; declaring them in a non-standard way would serialize to
        # invalid XML or clobber the standard xml binding.
        doc = parse("<root/>")
        el = doc.document_element
        with pytest.raises(ValueError):  # xmlns prefix is reserved
            doc.set_namespace_declaration(el, "xmlns", "urn:x")
        with pytest.raises(ValueError):  # xml prefix bound elsewhere
            doc.set_namespace_declaration(el, "xml", "urn:wrong")
        with pytest.raises(ValueError):  # XML namespace under another prefix
            doc.set_namespace_declaration(el, "foo", self.XML_NS)
        with pytest.raises(ValueError):  # xmlns namespace is never declarable
            doc.set_namespace_declaration(el, "p", self.XMLNS_NS)
        # The canonical xml -> XML-namespace binding is still allowed.
        doc.set_namespace_declaration(el, "xml", self.XML_NS)

    def test_prefix_requires_namespace_uri(self):
        # A prefix is only meaningful with a namespace URI; supplying one
        # without a namespace is rejected rather than silently dropped.
        doc = Document.empty()
        with pytest.raises(ValueError):
            doc.create_element("e", namespace_uri=None, prefix="p")
        el = doc.create_element("e")
        with pytest.raises(ValueError):
            el.set_attribute("a", "v", namespace_uri=None, prefix="p")
        with pytest.raises(ValueError):
            el.set_qname("n", namespace_uri=None, prefix="p")

    def test_xml_prefix_attribute_is_allowed(self):
        # The reserved-prefix checks must not block the legitimate xml:lang
        # attribute (prefix xml bound to the XML namespace).
        doc = Document.empty()
        el = doc.create_element("e")
        el.set_attribute("lang", "en", namespace_uri=self.XML_NS, prefix="xml")
        assert el.get_attribute("lang", namespace_uri=self.XML_NS) == "en"

    def test_qname_rejects_reserved_namespace_bindings(self):
        # create_element/set_attribute/set_qname must also enforce the XML
        # Namespaces reserved bindings, so a QName cannot use the xmlns prefix,
        # rebind the xml prefix or XML namespace, or sit in the xmlns namespace.
        doc = Document.empty()
        el = doc.create_element("e")
        with pytest.raises(ValueError):  # element in the xmlns namespace
            doc.create_element("x", namespace_uri=self.XMLNS_NS, prefix="p")
        with pytest.raises(ValueError):  # xmlns prefix on an attribute
            el.set_attribute("a", "v", namespace_uri="urn:y", prefix="xmlns")
        with pytest.raises(ValueError):  # xmlns prefix on an element name
            el.set_qname("n", namespace_uri="urn:y", prefix="xmlns")
        with pytest.raises(ValueError):  # xml prefix bound to a non-XML namespace
            el.set_attribute("a", "v", namespace_uri="urn:wrong", prefix="xml")
        with pytest.raises(ValueError):  # XML namespace under a different prefix
            el.set_attribute("a", "v", namespace_uri=self.XML_NS, prefix="other")

    def test_native_mutators_reject_xml_incompatible_strings(self):
        """Native DOM entry points must reject XML-incompatible stored strings."""
        doc = Document.empty()
        bad = "\x05"
        bad_ns = f"urn:{bad}"

        with pytest.raises(ValueError, match="XML compatible"):
            doc.create_element("item", namespace_uri=bad_ns, prefix="p")
        with pytest.raises(ValueError, match="XML compatible"):
            doc.create_text(bad)
        with pytest.raises(ValueError, match="XML compatible"):
            doc.create_comment(bad)
        with pytest.raises(ValueError, match="XML compatible"):
            doc.create_cdata(bad)
        with pytest.raises(ValueError, match="XML compatible"):
            doc.create_processing_instruction("target", bad)
        with pytest.raises(ValueError, match="XML compatible"):
            QName("item", namespace_uri=bad_ns, prefix="p")

        root = doc.create_element("root")
        with pytest.raises(ValueError, match="XML compatible"):
            doc.set_namespace_declaration(root, "p", bad_ns)
        with pytest.raises(ValueError, match="XML compatible"):
            root.set_attribute("key", bad)
        with pytest.raises(ValueError, match="XML compatible"):
            root.set_attribute("key", "value", namespace_uri=bad_ns, prefix="p")
        with pytest.raises(ValueError, match="XML compatible"):
            root.set_qname("item", namespace_uri=bad_ns, prefix="p")

        text = doc.create_text("ok")
        with pytest.raises(ValueError, match="XML compatible"):
            text.set_text(bad)

        pi = doc.create_processing_instruction("target", None)
        with pytest.raises(ValueError, match="XML compatible"):
            pi.set_pi_data(bad)

    def test_native_wrong_kind_errors_precede_string_validation(self):
        """Wrong node kind errors should win before validating unused strings."""
        doc = Document.empty()
        root = doc.create_element("root")
        text = doc.create_text("ok")
        bad = "\x05"
        bad_ns = f"urn:{bad}"

        with pytest.raises(ValueError, match="Node is not an element"):
            text.set_attribute("key", bad)
        with pytest.raises(ValueError, match="Node is not an element"):
            text.set_attribute("key", "value", namespace_uri=bad_ns, prefix="p")
        with pytest.raises(ValueError, match="Node is not an element"):
            text.set_qname("item", namespace_uri=bad_ns, prefix="p")
        with pytest.raises(ValueError, match="Node is not an element"):
            doc.set_namespace_declaration(text, "p", bad_ns)
        with pytest.raises(ValueError, match="Node is not a text, cdata, or comment node"):
            root.set_text(bad)
        with pytest.raises(ValueError, match="Node is not a processing instruction"):
            root.set_pi_data(bad)

    def test_append_child(self):
        doc = parse("<root/>")
        child = doc.create_element("child")
        doc.append_child(doc.document_element, child)
        assert len(doc.document_element) == 1
        assert doc.document_element[0].tag.local_name == "child"

    def test_append_child_rejects_foreign_handles(self):
        """Foreign append_child handles must not be resolved inside this document."""
        other = parse("<other><x/></other>")
        doc = parse("<root/>")
        child = doc.create_element("child")

        with pytest.raises(ValueError, match="parent.*different Document"):
            doc.append_child(other.document_element, child)

        with pytest.raises(ValueError, match="child.*different Document"):
            doc.append_child(doc.document_element, other.create_element("foreign"))

        assert other.to_xml() == "<other><x/></other>"
        assert doc.to_xml() == "<root/>"

    def test_insert_before(self):
        doc = parse("<root><b/></root>")
        a = doc.create_element("a")
        root = doc.document_element
        b = root.children[0]
        doc.insert_before(root, a, b)
        children = root.children
        assert children[0].tag.local_name == "a"
        assert children[1].tag.local_name == "b"

    def test_insert_before_rejects_foreign_handles(self):
        """insert_before must reject every foreign same-document node argument."""
        other = parse("<other><x/><y/></other>")
        doc = parse("<root><ref/><keep/></root>")

        with pytest.raises(ValueError, match="parent.*different Document"):
            doc.insert_before(
                other.document_element,
                doc.create_element("new"),
                doc.document_element.children[0],
            )
        with pytest.raises(ValueError, match="new_child.*different Document"):
            doc.insert_before(
                doc.document_element,
                other.create_element("foreign"),
                doc.document_element.children[0],
            )
        with pytest.raises(ValueError, match="reference.*different Document"):
            doc.insert_before(
                doc.document_element,
                doc.create_element("new"),
                other.document_element.children[0],
            )

        assert other.to_xml() == "<other><x/><y/></other>"
        assert doc.to_xml() == "<root><ref/><keep/></root>"

    def test_insert_after(self):
        doc = parse("<root><a/></root>")
        b = doc.create_element("b")
        root = doc.document_element
        a = root.children[0]
        doc.insert_after(root, b, a)
        children = root.children
        assert children[0].tag.local_name == "a"
        assert children[1].tag.local_name == "b"

    def test_insert_after_rejects_foreign_handles(self):
        """insert_after must reject every foreign same-document node argument."""
        other = parse("<other><x/><y/></other>")
        doc = parse("<root><ref/><keep/></root>")

        with pytest.raises(ValueError, match="parent.*different Document"):
            doc.insert_after(
                other.document_element,
                doc.create_element("new"),
                doc.document_element.children[0],
            )
        with pytest.raises(ValueError, match="new_child.*different Document"):
            doc.insert_after(
                doc.document_element,
                other.create_element("foreign"),
                doc.document_element.children[0],
            )
        with pytest.raises(ValueError, match="reference.*different Document"):
            doc.insert_after(
                doc.document_element,
                doc.create_element("new"),
                other.document_element.children[0],
            )

        assert other.to_xml() == "<other><x/><y/></other>"
        assert doc.to_xml() == "<root><ref/><keep/></root>"

    def test_remove_child(self):
        doc = parse("<root><child/></root>")
        root = doc.document_element
        child = root.children[0]
        doc.remove_child(root, child)
        assert len(root.children) == 0

    def test_remove_child_rejects_foreign_handles(self):
        """Foreign remove_child handles must not remove same-id local nodes."""
        other = parse("<other><x/><y/></other>")
        doc = parse("<root><child/><keep/></root>")

        with pytest.raises(ValueError, match="parent.*different Document"):
            doc.remove_child(other.document_element, doc.document_element.children[0])
        with pytest.raises(ValueError, match="child.*different Document"):
            doc.remove_child(doc.document_element, other.document_element.children[0])

        assert other.to_xml() == "<other><x/><y/></other>"
        assert doc.to_xml() == "<root><child/><keep/></root>"

    def test_replace_child(self):
        doc = parse("<root><old/></root>")
        root = doc.document_element
        old = root.children[0]
        new = doc.create_element("new")
        doc.replace_child(root, new, old)
        assert root.children[0].tag.local_name == "new"

    def test_replace_child_rejects_foreign_parent(self):
        """A foreign parent must not select a same-id parent in this document."""
        other = parse("<other><x/><y/></other>")
        doc = parse("<root><old/><keep/></root>")
        old = doc.document_element.children[0]
        new = doc.create_element("new")

        with pytest.raises(ValueError, match="parent.*different Document"):
            doc.replace_child(other.document_element, new, old)

        assert other.to_xml() == "<other><x/><y/></other>"
        assert doc.to_xml() == "<root><old/><keep/></root>"

    def test_replace_child_rejects_foreign_old_child(self):
        """A foreign old_child must not replace a same-id child here."""
        other = parse("<other><x/><y/></other>")
        doc = parse("<root><old/><keep/></root>")
        new = doc.create_element("new")

        with pytest.raises(ValueError, match="old_child.*different Document"):
            doc.replace_child(
                doc.document_element,
                new,
                other.document_element.children[0],
            )

        assert other.to_xml() == "<other><x/><y/></other>"
        assert doc.to_xml() == "<root><old/><keep/></root>"

    def test_replace_child_rejects_foreign_new_child(self):
        """A foreign new_child must not resolve to a same-id local node."""
        other = parse("<other><x/><y/></other>")
        foreign_new = other.create_element("foreign")
        doc = parse("<root><old/><keep/></root>")
        doc.create_element("local_decoy")

        with pytest.raises(ValueError, match="new_child.*different Document"):
            doc.replace_child(
                doc.document_element,
                foreign_new,
                doc.document_element.children[0],
            )

        assert other.to_xml() == "<other><x/><y/></other>"
        assert doc.to_xml() == "<root><old/><keep/></root>"

    def test_detach(self):
        doc = parse("<root><child>text</child></root>")
        root = doc.document_element
        child = root.children[0]
        doc.detach(child)
        assert len(root.children) == 0
        # Re-attach
        doc.append_child(root, child)
        assert len(root.children) == 1
        assert root.children[0].tag.local_name == "child"

    def test_detach_rejects_foreign_node(self):
        """detach must not detach a same-id local node for a foreign handle."""
        other = parse("<other><x/><y/></other>")
        doc = parse("<root><child/><keep/></root>")

        with pytest.raises(ValueError, match="node.*different Document"):
            doc.detach(other.document_element.children[0])

        assert other.to_xml() == "<other><x/><y/></other>"
        assert doc.to_xml() == "<root><child/><keep/></root>"

    def test_set_namespace_declaration_rejects_foreign_node(self):
        """Namespace mutation must reject foreign node handles before id lookup."""
        other = parse("<other/>")
        doc = parse("<root/>")

        with pytest.raises(ValueError, match="node.*different Document"):
            doc.set_namespace_declaration(other.document_element, "p", "urn:test")

        assert other.to_xml() == "<other/>"
        assert doc.to_xml() == "<root/>"

    # -- Serialization --------------------------------------------------------

    def test_to_xml(self):
        doc = parse("<root><child/></root>")
        assert doc.to_xml() == "<root><child/></root>"

    def test_to_xml_with_options_pretty(self):
        doc = parse("<root><child/></root>")
        pretty = doc.to_xml_with_options(indent="  ")
        assert "\n" in pretty
        assert "  <child/>" in pretty

    def test_to_xml_with_options_expand_empty(self):
        doc = parse("<root/>")
        result = doc.to_xml_with_options(expand_empty_elements=True)
        assert result == "<root></root>"

    def test_write_to_file(self, tmp_path):
        doc = parse("<root><child/></root>")
        path = str(tmp_path / "output.xml")
        doc.write_to_file(path)
        with open(path) as f:
            assert f.read() == "<root><child/></root>"

    # -- XPath preparation ----------------------------------------------------

    def test_prepare_xpath(self):
        doc = parse("<root/>")
        doc.prepare_xpath()  # Should not raise


# ============================================================================
# Node
# ============================================================================


class TestNode:
    def test_kind_element(self):
        doc = parse("<root/>")
        assert doc.document_element.kind == "element"

    def test_kind_text(self):
        doc = parse("<root>hello</root>")
        child = doc.document_element.children[0]
        assert child.kind == "text"

    def test_kind_comment(self):
        doc = parse("<root><!--c--></root>")
        child = doc.document_element.children[0]
        assert child.kind == "comment"

    def test_kind_cdata(self):
        doc = parse("<root><![CDATA[data]]></root>")
        child = doc.document_element.children[0]
        assert child.kind == "cdata"

    def test_kind_pi(self):
        doc = parse("<root><?pi data?></root>")
        child = doc.document_element.children[0]
        assert child.kind == "processing_instruction"

    def test_tag_for_element(self):
        doc = parse("<root/>")
        assert doc.document_element.tag.local_name == "root"

    def test_tag_for_non_element(self):
        doc = parse("<root>text</root>")
        text_node = doc.document_element.children[0]
        assert text_node.tag is None

    def test_text_for_text_node(self):
        doc = parse("<root>hello</root>")
        text_node = doc.document_element.children[0]
        assert text_node.text == "hello"

    def test_text_content_deep(self):
        doc = parse("<root>a<child>b</child>c</root>")
        assert doc.document_element.text_content == "abc"

    def test_attributes(self):
        doc = parse('<root a="1" b="2"/>')
        attrs = doc.document_element.attributes
        assert len(attrs) == 2
        names = {a.name.local_name for a in attrs}
        assert names == {"a", "b"}

    def test_get_attribute(self):
        doc = parse('<root key="val"/>')
        assert doc.document_element.get_attribute("key") == "val"
        assert doc.document_element.get_attribute("missing") is None

    def test_get_attribute_ns(self):
        doc = parse('<root xmlns:ns="urn:test" ns:key="val"/>')
        assert (
            doc.document_element.get_attribute("key", namespace_uri="urn:test") == "val"
        )

    def test_set_attribute(self):
        doc = parse("<root/>")
        old = doc.document_element.set_attribute("key", "val")
        assert old is None
        assert doc.document_element.get_attribute("key") == "val"

    def test_set_attribute_replace(self):
        doc = parse('<root key="old"/>')
        old = doc.document_element.set_attribute("key", "new")
        assert old == "old"
        assert doc.document_element.get_attribute("key") == "new"

    def test_set_attribute_with_namespace(self):
        doc = parse("<root/>")
        doc.document_element.set_attribute(
            "key", "val", namespace_uri="urn:test", prefix="ns"
        )
        assert (
            doc.document_element.get_attribute("key", namespace_uri="urn:test") == "val"
        )

    def test_set_attribute_rejects_invalid_names(self):
        # Attribute names are written as markup.  Values are escaped elsewhere,
        # but names must be syntactically valid before storage.
        doc = parse("<root/>")
        el = doc.document_element
        with pytest.raises(ValueError):
            el.set_attribute('a="v"/><evil foo', "z")
        with pytest.raises(ValueError):
            el.set_attribute("key", "val", namespace_uri="urn:test", prefix="bad prefix")

    def test_set_qname_rejects_invalid_names(self):
        # Renaming an existing node has the same serialization risk as creating
        # it with a bad name.
        doc = parse("<root/>")
        with pytest.raises(ValueError):
            doc.document_element.set_qname('safe injected="1"')

    def test_remove_attribute(self):
        doc = parse('<root key="val"/>')
        old = doc.document_element.remove_attribute("key")
        assert old == "val"
        assert doc.document_element.get_attribute("key") is None

    def test_remove_attribute_missing(self):
        doc = parse("<root/>")
        assert doc.document_element.remove_attribute("missing") is None

    def test_remove_attribute_namespace_exact(self):
        # remove_attribute matches both local name and namespace: a plain name
        # only targets the no-namespace attribute, and a URI targets exactly
        # that namespace. An attribute sharing the local name in a different
        # namespace must be left untouched.
        doc = parse(
            '<root xmlns:a="urn:a" xmlns:b="urn:b" '
            'k="plain" a:k="va" b:k="vb"/>'
        )
        el = doc.document_element

        def attr_map():
            # Map of (namespace_uri, local_name) -> value for every attribute.
            return {
                (a.name.namespace_uri, a.name.local_name): a.value
                for a in el.attributes
            }

        # A plain name removes only the no-namespace attribute.
        assert el.remove_attribute("k") == "plain"
        assert attr_map() == {("urn:a", "k"): "va", ("urn:b", "k"): "vb"}
        # A namespace URI removes exactly the attribute in that namespace.
        assert el.remove_attribute("k", namespace_uri="urn:a") == "va"
        assert attr_map() == {("urn:b", "k"): "vb"}
        # A non-matching namespace removes nothing.
        assert el.remove_attribute("k", namespace_uri="urn:missing") is None
        assert attr_map() == {("urn:b", "k"): "vb"}

    def test_parent(self):
        doc = parse("<root><child/></root>")
        child = doc.document_element.children[0]
        parent = child.parent
        assert parent.tag.local_name == "root"

    def test_parent_of_root_element(self):
        doc = parse("<root/>")
        parent = doc.document_element.parent
        assert parent.kind == "document"

    def test_children(self):
        doc = parse("<root><a/><b/><c/></root>")
        children = doc.document_element.children
        assert len(children) == 3
        assert children[0].tag.local_name == "a"
        assert children[2].tag.local_name == "c"

    def test_line_and_column(self):
        doc = parse("<root>\n  <child/>\n</root>")
        # First child is a text node ("\n  "), second is <child/>
        children = doc.document_element.children
        child_el = [c for c in children if c.kind == "element"][0]
        # line/column are available and return non-negative integers
        assert isinstance(child_el.line, int)
        assert isinstance(child_el.column, int)
        assert child_el.line >= 1

    def test_to_xml(self):
        doc = parse("<root><child>text</child></root>")
        child = doc.document_element.children[0]
        assert child.to_xml() == "<child>text</child>"

    def test_to_xml_with_options(self):
        doc = parse("<root><child><sub/></child></root>")
        child = doc.document_element.children[0]
        pretty = child.to_xml_with_options(indent="  ")
        assert "\n" in pretty

    def test_get_elements_by_tag_name(self):
        doc = parse("<root><a><b/></a><b/></root>")
        nodes = doc.document_element.get_elements_by_tag_name("b")
        assert len(nodes) == 2

    def test_get_elements_by_tag_name_ns(self):
        doc = parse('<root xmlns:ns="urn:test"><ns:x/><x/></root>')
        nodes = doc.document_element.get_elements_by_tag_name_ns("urn:test", "x")
        assert len(nodes) == 1

    # -- Dunder methods -------------------------------------------------------

    def test_repr_element(self):
        doc = parse("<root/>")
        assert "root" in repr(doc.document_element)

    def test_repr_text(self):
        doc = parse("<root>hello</root>")
        text = doc.document_element.children[0]
        assert "text=" in repr(text)

    def test_repr_comment(self):
        doc = parse("<root><!--comm--></root>")
        c = doc.document_element.children[0]
        assert "comment=" in repr(c)

    def test_repr_document(self):
        doc = parse("<root/>")
        assert "document" in repr(doc.root)

    def test_str(self):
        doc = parse("<root/>")
        assert str(doc.document_element) == "<root/>"

    def test_len(self):
        doc = parse("<root><a/><b/></root>")
        assert len(doc.document_element) == 2

    def test_iter(self):
        doc = parse("<root><a/><b/><c/></root>")
        names = [n.tag.local_name for n in doc.document_element]
        assert names == ["a", "b", "c"]

    def test_getitem(self):
        doc = parse("<root><a/><b/><c/></root>")
        root = doc.document_element
        assert root[0].tag.local_name == "a"
        assert root[1].tag.local_name == "b"
        assert root[-1].tag.local_name == "c"

    def test_getitem_out_of_range(self):
        doc = parse("<root><a/></root>")
        with pytest.raises(IndexError):
            doc.document_element[5]

    def test_bool(self):
        doc = parse("<root/>")
        assert bool(doc.document_element) is True


# ============================================================================
# QName
# ============================================================================


class TestQName:
    def test_local_only(self):
        q = QName("root")
        assert q.local_name == "root"
        assert q.namespace_uri is None
        assert q.prefix is None

    def test_with_namespace(self):
        q = QName("item", namespace_uri="urn:test")
        assert q.namespace_uri == "urn:test"

    def test_with_prefix(self):
        q = QName("item", namespace_uri="urn:test", prefix="ns")
        assert q.prefix == "ns"
        assert q.prefixed_name == "ns:item"

    def test_rejects_invalid_names(self):
        # QName stores local name and prefix separately, so each must be an
        # NCName.  This mirrors the validation used by DOM construction.
        with pytest.raises(ValueError):
            QName("bad name")
        with pytest.raises(ValueError):
            QName("item", namespace_uri="urn:test", prefix="bad prefix")

    def test_prefixed_name_no_prefix(self):
        q = QName("root")
        assert q.prefixed_name == "root"

    def test_eq(self):
        a = QName("item", namespace_uri="urn:test")
        b = QName("item", namespace_uri="urn:test")
        assert a == b

    def test_eq_different_prefix_same_ns(self):
        a = QName("item", namespace_uri="urn:test", prefix="a")
        b = QName("item", namespace_uri="urn:test", prefix="b")
        assert a == b  # equality is by local_name + namespace_uri

    def test_neq(self):
        a = QName("item", namespace_uri="urn:a")
        b = QName("item", namespace_uri="urn:b")
        assert a != b

    def test_hash(self):
        a = QName("item", namespace_uri="urn:test")
        b = QName("item", namespace_uri="urn:test")
        assert hash(a) == hash(b)
        s = {a, b}
        assert len(s) == 1

    def test_repr_simple(self):
        q = QName("root")
        assert repr(q) == "QName('root')"

    def test_repr_with_ns(self):
        q = QName("item", namespace_uri="urn:test")
        assert "urn:test" in repr(q)

    def test_str(self):
        # A prefix is only meaningful alongside a namespace URI.
        q = QName("item", namespace_uri="urn:test", prefix="ns")
        assert str(q) == "ns:item"

    def test_prefix_without_namespace_rejected(self):
        # QName enforces the same invariants as the DOM builders: a prefix
        # without a namespace URI, or a reserved xml/xmlns binding, is rejected
        # at construction rather than producing an invalid QName downstream.
        with pytest.raises(ValueError):
            QName("item", prefix="ns")
        with pytest.raises(ValueError):
            QName("item", namespace_uri="urn:test", prefix="xmlns")
        with pytest.raises(ValueError):
            QName("item", namespace_uri="urn:test", prefix="xml")


# ============================================================================
# Attribute
# ============================================================================


class TestAttribute:
    def test_attribute_from_parsed(self):
        doc = parse('<root key="val"/>')
        attr = doc.document_element.attributes[0]
        assert attr.name.local_name == "key"
        assert attr.value == "val"

    def test_repr(self):
        doc = parse('<root key="val"/>')
        attr = doc.document_element.attributes[0]
        assert "key" in repr(attr)
        assert "val" in repr(attr)

    def test_str(self):
        doc = parse('<root key="val"/>')
        attr = doc.document_element.attributes[0]
        assert str(attr) == 'key="val"'


# ============================================================================
# XPathEvaluator
# ============================================================================


class TestXPathEvaluator:
    def test_basic_select(self):
        doc = parse("<root><a/><b/></root>")
        doc.prepare_xpath()
        xpath = XPathEvaluator()
        nodes = xpath.select(doc, "/root/a")
        assert len(nodes) == 1
        assert nodes[0].tag.local_name == "a"

    def test_evaluate_nodeset(self):
        doc = parse("<root><item/><item/></root>")
        doc.prepare_xpath()
        xpath = XPathEvaluator()
        result = xpath.evaluate(doc, "/root/item")
        assert isinstance(result, list)
        assert len(result) == 2

    def test_evaluate_string(self):
        doc = parse("<root>hello</root>")
        doc.prepare_xpath()
        xpath = XPathEvaluator()
        result = xpath.evaluate(doc, "string(/root)")
        assert result == "hello"

    def test_evaluate_number(self):
        doc = parse("<root><a/><a/><a/></root>")
        doc.prepare_xpath()
        xpath = XPathEvaluator()
        result = xpath.evaluate(doc, "count(/root/a)")
        assert result == 3.0

    def test_evaluate_boolean(self):
        doc = parse("<root><a/></root>")
        doc.prepare_xpath()
        xpath = XPathEvaluator()
        result = xpath.evaluate(doc, "boolean(/root/a)")
        assert result is True

    def test_namespace_aware(self):
        doc = parse('<root xmlns:ns="urn:test"><ns:item/></root>')
        doc.prepare_xpath()
        xpath = XPathEvaluator()
        xpath.add_namespace("ns", "urn:test")
        nodes = xpath.select(doc, "/root/ns:item")
        assert len(nodes) == 1

    def test_context_node(self):
        doc = parse("<root><a><b/></a></root>")
        doc.prepare_xpath()
        xpath = XPathEvaluator()
        a = doc.get_elements_by_tag_name("a")[0]
        nodes = xpath.select(doc, "b", context=a)
        assert len(nodes) == 1
        assert nodes[0].tag.local_name == "b"

    def test_select_rejects_foreign_context_node(self):
        """A foreign XPath context must not select a same-id node in doc."""
        other = parse("<other><foreign/><ignored/></other>")
        doc = parse("<root><public/><secret/></root>")
        other.prepare_xpath()
        doc.prepare_xpath()
        xpath = XPathEvaluator()

        with pytest.raises(ValueError, match="context.*different Document"):
            xpath.select(doc, ".", context=other.document_element)
        with pytest.raises(ValueError, match="context.*different Document"):
            xpath.select(doc, ".", context=other.document_element.children[0])

    def test_evaluate_rejects_foreign_context_node(self):
        """Foreign XPath contexts must not redirect scalar evaluation."""
        other = parse("<other><foreign/><ignored/></other>")
        doc = parse("<root><public/><secret/></root>")
        other.prepare_xpath()
        doc.prepare_xpath()
        xpath = XPathEvaluator()

        with pytest.raises(ValueError, match="context.*different Document"):
            xpath.evaluate(doc, "name(.)", context=other.document_element.children[0])

    def test_invalid_xpath(self):
        doc = parse("<root/>")
        doc.prepare_xpath()
        xpath = XPathEvaluator()
        with pytest.raises(XPathError):
            xpath.evaluate(doc, "///invalid[")

    def test_predicate(self):
        doc = parse("<root><a id='1'/><a id='2'/></root>")
        doc.prepare_xpath()
        xpath = XPathEvaluator()
        nodes = xpath.select(doc, "/root/a[@id='2']")
        assert len(nodes) == 1

    def test_descendant(self):
        doc = parse("<root><a><b><c/></b></a></root>")
        doc.prepare_xpath()
        xpath = XPathEvaluator()
        nodes = xpath.select(doc, "//c")
        assert len(nodes) == 1

    def test_repr(self):
        xpath = XPathEvaluator()
        assert repr(xpath) == "XPathEvaluator()"


# ============================================================================
# XsdValidator
# ============================================================================


SIMPLE_SCHEMA = """\
<?xml version="1.0" encoding="UTF-8"?>
<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema">
  <xs:element name="root">
    <xs:complexType>
      <xs:sequence>
        <xs:element name="name" type="xs:string"/>
        <xs:element name="age" type="xs:integer"/>
      </xs:sequence>
    </xs:complexType>
  </xs:element>
</xs:schema>
"""


class TestXsdValidator:
    def test_valid_document(self):
        validator = XsdValidator(SIMPLE_SCHEMA)
        errors = validator.validate_str("<root><name>Alice</name><age>30</age></root>")
        assert len(errors) == 0

    def test_invalid_document(self):
        validator = XsdValidator(SIMPLE_SCHEMA)
        errors = validator.validate_str("<root><name>Alice</name></root>")
        assert len(errors) > 0

    def test_is_valid(self):
        validator = XsdValidator(SIMPLE_SCHEMA)
        doc = parse("<root><name>Alice</name><age>30</age></root>")
        assert validator.is_valid(doc) is True

    def test_is_valid_false(self):
        validator = XsdValidator(SIMPLE_SCHEMA)
        doc = parse("<root><name>Alice</name></root>")
        assert validator.is_valid(doc) is False

    def test_is_valid_str(self):
        validator = XsdValidator(SIMPLE_SCHEMA)
        assert (
            validator.is_valid_str("<root><name>Alice</name><age>30</age></root>")
            is True
        )

    def test_is_valid_str_malformed(self):
        validator = XsdValidator(SIMPLE_SCHEMA)
        # Malformed XML should return False, not raise
        assert validator.is_valid_str("<root>") is False

    def test_validate_with_document(self):
        validator = XsdValidator(SIMPLE_SCHEMA)
        doc = parse("<root><name>Alice</name><age>30</age></root>")
        errors = validator.validate(doc)
        assert len(errors) == 0

    def test_validation_error_details(self):
        validator = XsdValidator(SIMPLE_SCHEMA)
        errors = validator.validate_str("<root><wrong/></root>")
        assert len(errors) > 0
        err = errors[0]
        assert isinstance(err.message, str)
        assert len(err.message) > 0

    def test_validation_error_repr(self):
        validator = XsdValidator(SIMPLE_SCHEMA)
        errors = validator.validate_str("<root><wrong/></root>")
        r = repr(errors[0])
        assert "ValidationError" in r

    def test_validation_error_str(self):
        validator = XsdValidator(SIMPLE_SCHEMA)
        errors = validator.validate_str("<root><wrong/></root>")
        s = str(errors[0])
        assert len(s) > 0

    def test_invalid_schema(self):
        with pytest.raises(XmlParseError):
            XsdValidator("<not valid xml")

    def test_set_enforce_qname_length_facets(self):
        schema = """\
<?xml version="1.0" encoding="UTF-8"?>
<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema">
  <xs:element name="root" type="xs:string"/>
</xs:schema>
"""
        validator = XsdValidator(schema)
        validator.set_enforce_qname_length_facets(False)
        # Should still work for basic types
        assert validator.is_valid_str("<root>hello</root>") is True

    def test_facet_validation(self):
        schema = """\
<?xml version="1.0" encoding="UTF-8"?>
<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema">
  <xs:element name="code">
    <xs:simpleType>
      <xs:restriction base="xs:string">
        <xs:minLength value="3"/>
        <xs:maxLength value="5"/>
      </xs:restriction>
    </xs:simpleType>
  </xs:element>
</xs:schema>
"""
        validator = XsdValidator(schema)
        assert validator.is_valid_str("<code>abc</code>") is True
        assert validator.is_valid_str("<code>ab</code>") is False
        assert validator.is_valid_str("<code>abcdef</code>") is False

    def test_pattern_validation(self):
        schema = """\
<?xml version="1.0" encoding="UTF-8"?>
<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema">
  <xs:element name="zip">
    <xs:simpleType>
      <xs:restriction base="xs:string">
        <xs:pattern value="[0-9]{5}"/>
      </xs:restriction>
    </xs:simpleType>
  </xs:element>
</xs:schema>
"""
        validator = XsdValidator(schema)
        assert validator.is_valid_str("<zip>12345</zip>") is True
        assert validator.is_valid_str("<zip>abcde</zip>") is False
        assert validator.is_valid_str("<zip>1234</zip>") is False

    def test_repr(self):
        validator = XsdValidator(SIMPLE_SCHEMA)
        assert repr(validator) == "XsdValidator(...)"


# ============================================================================
# XmlWriter
# ============================================================================


class TestXmlWriter:
    def test_simple_element(self):
        w = XmlWriter()
        w.start_element("root")
        w.end_element("root")
        assert w.to_string() == "<root></root>"

    def test_with_declaration(self):
        w = XmlWriter()
        w.write_declaration()
        w.start_element("root")
        w.end_element("root")
        result = w.to_string()
        assert result.startswith('<?xml version="1.0" encoding="UTF-8"?>')

    def test_declaration_full(self):
        w = XmlWriter()
        w.write_declaration_full("1.0", "UTF-8", True)
        result = w.to_string()
        assert 'standalone="yes"' in result

    def test_attributes(self):
        w = XmlWriter()
        w.start_element("root", [("key", "val")])
        w.end_element("root")
        assert 'key="val"' in w.to_string()

    def test_text(self):
        w = XmlWriter()
        w.start_element("root")
        w.text("hello & world")
        w.end_element("root")
        assert "<root>hello &amp; world</root>" == w.to_string()

    def test_cdata(self):
        w = XmlWriter()
        w.start_element("root")
        w.cdata("data")
        w.end_element("root")
        assert "<![CDATA[data]]>" in w.to_string()

    def test_comment(self):
        w = XmlWriter()
        w.start_element("root")
        w.comment("a comment")
        w.end_element("root")
        assert "<!--a comment-->" in w.to_string()

    def test_processing_instruction(self):
        w = XmlWriter()
        w.processing_instruction("target", "data")
        assert "<?target data?>" in w.to_string()

    def test_processing_instruction_no_data(self):
        w = XmlWriter()
        w.processing_instruction("target", None)
        assert "<?target?>" in w.to_string()

    def test_processing_instruction_rejects_invalid_target(self):
        # XmlWriter is intentionally low-level, but element/attribute/PI names
        # are still structural XML and are not escaped by the writer.
        w = XmlWriter()
        with pytest.raises(ValueError):
            w.processing_instruction("bad target", "data")

    def test_empty_element(self):
        w = XmlWriter()
        w.empty_element("br")
        assert w.to_string() == "<br/>"

    def test_empty_element_expanded(self):
        w = XmlWriter()
        w.empty_element_expanded("br")
        assert w.to_string() == "<br></br>"

    def test_rejects_invalid_names(self):
        # raw() remains the explicit escape hatch for trusted XML fragments;
        # the structured writer methods reject names that would inject markup.
        w = XmlWriter()
        with pytest.raises(ValueError):
            w.start_element('x/><evil attr="1"')
        with pytest.raises(ValueError):
            w.start_element("root", [('a="v"/><evil foo', "z")])
        with pytest.raises(ValueError):
            w.end_element('x injected="1"')
        with pytest.raises(ValueError):
            w.empty_element("bad name")
        with pytest.raises(ValueError):
            w.empty_element_expanded("bad name")

    def test_raw(self):
        w = XmlWriter()
        w.raw("<raw>content</raw>")
        assert w.to_string() == "<raw>content</raw>"

    def test_to_bytes(self):
        w = XmlWriter()
        w.start_element("root")
        w.end_element("root")
        data = w.to_bytes()
        assert isinstance(data, bytes)
        assert data == b"<root></root>"

    def test_str(self):
        w = XmlWriter()
        w.start_element("root")
        w.end_element("root")
        assert str(w) == "<root></root>"

    def test_repr(self):
        w = XmlWriter()
        w.start_element("root")
        w.end_element("root")
        assert "XmlWriter" in repr(w)
        assert "len=" in repr(w)

    def test_len(self):
        w = XmlWriter()
        assert len(w) == 0
        w.start_element("a")
        w.end_element("a")
        assert len(w) > 0

    def test_bool_empty(self):
        w = XmlWriter()
        assert bool(w) is False

    def test_bool_nonempty(self):
        w = XmlWriter()
        w.start_element("a")
        w.end_element("a")
        assert bool(w) is True

    def test_complex_document(self):
        w = XmlWriter()
        w.write_declaration()
        w.start_element("root", [("xmlns", "urn:test")])
        w.start_element("item", [("id", "1")])
        w.text("First")
        w.end_element("item")
        w.start_element("item", [("id", "2")])
        w.text("Second")
        w.end_element("item")
        w.end_element("root")
        result = w.to_string()
        # Parse it back to verify it's valid XML
        doc = parse(result)
        items = doc.get_elements_by_tag_name("item")
        assert len(items) == 2


# ============================================================================
# XsdRegex
# ============================================================================


class TestXsdRegex:
    def test_simple_match(self):
        r = XsdRegex("[0-9]+")
        assert r.is_match("12345") is True
        assert r.is_match("abc") is False

    def test_full_match(self):
        """XSD regex is implicitly anchored — must match the entire string."""
        r = XsdRegex("[0-9]+")
        assert r.is_match("123abc") is False

    def test_pattern_property(self):
        r = XsdRegex("[a-z]+")
        assert r.pattern == "[a-z]+"

    def test_alternation(self):
        r = XsdRegex("cat|dog")
        assert r.is_match("cat") is True
        assert r.is_match("dog") is True
        assert r.is_match("bird") is False

    def test_quantifiers(self):
        r = XsdRegex("a{3}")
        assert r.is_match("aaa") is True
        assert r.is_match("aa") is False
        assert r.is_match("aaaa") is False

    def test_range_quantifier(self):
        r = XsdRegex("a{2,4}")
        assert r.is_match("a") is False
        assert r.is_match("aa") is True
        assert r.is_match("aaa") is True
        assert r.is_match("aaaa") is True
        assert r.is_match("aaaaa") is False

    def test_character_class(self):
        r = XsdRegex("[A-Za-z_][A-Za-z0-9_]*")
        assert r.is_match("hello") is True
        assert r.is_match("_var") is True
        assert r.is_match("123") is False

    def test_negated_class(self):
        r = XsdRegex("[^0-9]+")
        assert r.is_match("abc") is True
        assert r.is_match("123") is False

    def test_dot(self):
        r = XsdRegex("a.c")
        assert r.is_match("abc") is True
        assert r.is_match("a1c") is True
        assert r.is_match("ac") is False

    def test_unicode_category(self):
        r = XsdRegex("\\p{Lu}+")
        assert r.is_match("ABC") is True
        assert r.is_match("abc") is False

    def test_multi_char_escape(self):
        r = XsdRegex("\\d+")
        assert r.is_match("12345") is True
        assert r.is_match("abc") is False

    def test_invalid_pattern(self):
        with pytest.raises(ValueError, match="Invalid XSD regex"):
            XsdRegex("[invalid")

    def test_repr(self):
        r = XsdRegex("[a-z]+")
        assert repr(r) == "XsdRegex('[a-z]+')"

    def test_str(self):
        r = XsdRegex("[a-z]+")
        assert str(r) == "[a-z]+"


# ============================================================================
# Exceptions
# ============================================================================


class TestExceptions:
    def test_parse_error_is_exception(self):
        with pytest.raises(Exception):
            parse("<unclosed")

    def test_parse_error_type(self):
        with pytest.raises(XmlParseError):
            parse("<unclosed")

    def test_wellformedness_error(self):
        # Duplicate attributes trigger well-formedness error
        with pytest.raises((XmlWellFormednessError, XmlParseError)):
            parse('<root a="1" a="2"/>')

    def test_namespace_error(self):
        # Using an undeclared prefix triggers namespace error
        with pytest.raises((XmlNamespaceError, XmlParseError)):
            parse("<ns:root/>")

    def test_xpath_error(self):
        doc = parse("<root/>")
        doc.prepare_xpath()
        xpath = XPathEvaluator()
        with pytest.raises(XPathError):
            xpath.evaluate(doc, "///[[[")

    def test_xsd_validation_error_exception(self):
        """XsdValidationError should be a valid exception class."""
        assert issubclass(XsdValidationError, Exception)

    def test_exception_module_is_public_package(self):
        """Exceptions report ``__module__ == 'pyuppsala'`` so tracebacks and
        pickling resolve via the public package re-exports (there is no
        importable top-level ``_pyuppsala`` module)."""
        for exc in (
            XmlParseError,
            XmlWellFormednessError,
            XmlNamespaceError,
            XPathError,
            XsdValidationError,
        ):
            assert exc.__module__ == "pyuppsala"

    def test_exception_is_picklable(self):
        """A custom exception round-trips through pickle (regression: a bad
        ``__module__`` previously made this raise ``PicklingError``)."""
        import pickle

        original = XmlParseError("boom")
        restored = pickle.loads(pickle.dumps(original))
        assert isinstance(restored, XmlParseError)
        assert str(restored) == "boom"


# ============================================================================
# Round-trip / integration tests
# ============================================================================


class TestIntegration:
    def test_parse_modify_serialize(self):
        doc = parse("<root><item>old</item></root>")
        items = doc.get_elements_by_tag_name("item")
        # Remove text child, add new text
        text_node = items[0].children[0]
        doc.remove_child(items[0], text_node)
        new_text = doc.create_text("new")
        doc.append_child(items[0], new_text)
        result = doc.to_xml()
        assert "<item>new</item>" in result

    def test_build_and_validate(self):
        schema = """\
<?xml version="1.0" encoding="UTF-8"?>
<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema">
  <xs:element name="greeting" type="xs:string"/>
</xs:schema>
"""
        w = XmlWriter()
        w.start_element("greeting")
        w.text("Hello, World!")
        w.end_element("greeting")
        validator = XsdValidator(schema)
        assert validator.is_valid_str(w.to_string()) is True

    def test_xpath_on_modified_document(self):
        doc = parse("<root><a/></root>")
        b = doc.create_element("b")
        doc.append_child(doc.document_element, b)
        doc.prepare_xpath()
        xpath = XPathEvaluator()
        nodes = xpath.select(doc, "/root/b")
        assert len(nodes) == 1

    def test_namespace_roundtrip(self):
        xml = '<root xmlns="urn:default" xmlns:ns="urn:ns"><ns:child/></root>'
        doc = parse(xml)
        el = doc.document_element
        assert el.tag.namespace_uri == "urn:default"
        children = el.children
        assert children[0].tag.namespace_uri == "urn:ns"
        assert children[0].tag.prefix == "ns"

    def test_complex_xpath_workflow(self):
        xml = """\
<bookstore>
  <book category="fiction">
    <title>The Great Gatsby</title>
    <price>10.99</price>
  </book>
  <book category="non-fiction">
    <title>A Brief History of Time</title>
    <price>15.99</price>
  </book>
</bookstore>
"""
        doc = parse(xml)
        doc.prepare_xpath()
        xpath = XPathEvaluator()

        # Select all books
        books = xpath.select(doc, "//book")
        assert len(books) == 2

        # Select fiction books
        fiction = xpath.select(doc, "//book[@category='fiction']")
        assert len(fiction) == 1

        # Get title text
        title = xpath.evaluate(doc, "string(//book[@category='fiction']/title)")
        assert title == "The Great Gatsby"

        # Count books
        count = xpath.evaluate(doc, "count(//book)")
        assert count == 2.0

    def test_xsd_complex_type(self):
        schema = """\
<?xml version="1.0" encoding="UTF-8"?>
<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema">
  <xs:element name="person">
    <xs:complexType>
      <xs:sequence>
        <xs:element name="name" type="xs:string"/>
        <xs:element name="email" type="xs:string" minOccurs="0"/>
        <xs:element name="age" type="xs:positiveInteger"/>
      </xs:sequence>
      <xs:attribute name="id" type="xs:integer" use="required"/>
    </xs:complexType>
  </xs:element>
</xs:schema>
"""
        validator = XsdValidator(schema)

        # Valid
        assert validator.is_valid_str(
            '<person id="1"><name>Alice</name><age>30</age></person>'
        )

        # Valid with optional email
        assert validator.is_valid_str(
            '<person id="1"><name>Alice</name><email>a@b.com</email><age>30</age></person>'
        )

        # Missing required attribute
        assert not validator.is_valid_str(
            "<person><name>Alice</name><age>30</age></person>"
        )

        # Invalid age (not positive integer)
        assert not validator.is_valid_str(
            '<person id="1"><name>Alice</name><age>-5</age></person>'
        )

    def test_detach_and_reattach(self):
        doc = parse("<root><a/><b/><c/></root>")
        root = doc.document_element
        b = root.children[1]
        doc.detach(b)
        assert len(root.children) == 2
        assert root.children[0].tag.local_name == "a"
        assert root.children[1].tag.local_name == "c"

        # Reattach at the beginning
        doc.insert_before(root, b, root.children[0])
        assert root.children[0].tag.local_name == "b"
        assert root.children[1].tag.local_name == "a"
        assert root.children[2].tag.local_name == "c"

    def test_writer_roundtrip(self):
        """Build with XmlWriter, parse back, query with XPath."""
        w = XmlWriter()
        w.write_declaration()
        w.start_element("catalog")
        for i in range(5):
            w.start_element("product", [("id", str(i))])
            w.text(f"Product {i}")
            w.end_element("product")
        w.end_element("catalog")

        doc = parse(w.to_string())
        doc.prepare_xpath()
        xpath = XPathEvaluator()
        products = xpath.select(doc, "//product")
        assert len(products) == 5
        assert xpath.evaluate(doc, "string(//product[@id='3'])") == "Product 3"


# ============================================================================
# Uppsala 0.3.0 new APIs
# ============================================================================


class TestElementText:
    """Tests for Node.element_text property."""

    def test_simple_element(self):
        doc = parse("<name>hello</name>")
        root = doc.document_element
        assert root.element_text == "hello"

    def test_empty_element(self):
        doc = parse("<name/>")
        root = doc.document_element
        assert root.element_text is None

    def test_nested_elements(self):
        doc = parse("<root><a>first</a><b>second</b></root>")
        root = doc.document_element
        # element_text only gets the first text/cdata child, not nested text
        assert root.element_text is None
        children = root.children
        assert children[0].element_text == "first"
        assert children[1].element_text == "second"

    def test_cdata_child(self):
        doc = parse("<name><![CDATA[hello]]></name>")
        root = doc.document_element
        assert root.element_text == "hello"

    def test_mixed_content(self):
        doc = parse("<p>text<b>bold</b></p>")
        root = doc.document_element
        # Gets only the first text child
        assert root.element_text == "text"

    def test_non_element_node(self):
        doc = parse("<root>text</root>")
        text_node = doc.document_element.children[0]
        assert text_node.element_text is None


class TestSourceTracking:
    """Tests for Node.source, Node.source_range, and Document.input_text."""

    def test_input_text(self):
        xml = "<root>hello</root>"
        doc = parse(xml)
        assert doc.input_text == xml

    def test_input_text_empty_doc(self):
        doc = Document.empty()
        assert doc.input_text == ""

    def test_source_range(self):
        xml = "<root><child>text</child></root>"
        doc = parse(xml)
        root = doc.document_element
        rng = root.source_range
        assert rng is not None
        start, end = rng
        assert xml[start:end] == xml

    def test_source(self):
        xml = "<root><child>text</child></root>"
        doc = parse(xml)
        child = doc.document_element.children[0]
        assert child.source == "<child>text</child>"

    def test_source_none_for_created_node(self):
        doc = Document.empty()
        elem = doc.create_element("foo")
        assert elem.source is None
        assert elem.source_range is None

    def test_source_with_attributes(self):
        xml = '<root><item id="1">hello</item></root>'
        doc = parse(xml)
        item = doc.document_element.children[0]
        assert item.source == '<item id="1">hello</item>'

    def test_discard_input_is_noop_keeps_input_text_and_source(self):
        # Zero-copy contract: the retained input is the document's backing
        # storage, so discard_input() must NOT clear it. This guards against
        # reintroducing the old input-freeing behavior, which would now
        # invalidate the DOM's borrowed text.
        xml = "<root><child>text</child></root>"
        doc = parse(xml)
        doc.discard_input()
        assert doc.input_text == xml
        child = doc.document_element.children[0]
        assert child.source == "<child>text</child>"
        assert doc.document_element.source_range is not None


class TestNamespaceSearch:
    """Tests for first_child_element_by_name_ns and child_elements_by_name_ns."""

    NS = "urn:example"

    def test_first_child_element_by_name_ns(self):
        xml = '<root xmlns:a="urn:example"><a:x>1</a:x><a:y>2</a:y><a:x>3</a:x></root>'
        doc = parse(xml)
        root = doc.document_element
        first_x = root.first_child_element_by_name_ns(self.NS, "x")
        assert first_x is not None
        assert first_x.element_text == "1"

    def test_first_child_element_by_name_ns_not_found(self):
        xml = '<root xmlns:a="urn:example"><a:x>1</a:x></root>'
        doc = parse(xml)
        root = doc.document_element
        result = root.first_child_element_by_name_ns(self.NS, "missing")
        assert result is None

    def test_child_elements_by_name_ns(self):
        xml = '<root xmlns:a="urn:example"><a:x>1</a:x><a:y>2</a:y><a:x>3</a:x></root>'
        doc = parse(xml)
        root = doc.document_element
        xs = root.child_elements_by_name_ns(self.NS, "x")
        assert len(xs) == 2
        assert xs[0].element_text == "1"
        assert xs[1].element_text == "3"

    def test_child_elements_by_name_ns_empty(self):
        xml = '<root xmlns:a="urn:example"><a:x>1</a:x></root>'
        doc = parse(xml)
        root = doc.document_element
        result = root.child_elements_by_name_ns(self.NS, "missing")
        assert result == []

    def test_only_direct_children(self):
        xml = '<root xmlns:a="urn:example"><wrapper><a:x>nested</a:x></wrapper></root>'
        doc = parse(xml)
        root = doc.document_element
        # Should not find nested elements, only direct children
        result = root.child_elements_by_name_ns(self.NS, "x")
        assert result == []


class TestMatchesNameNs:
    """Tests for Node.matches_name_ns."""

    def test_matches(self):
        xml = '<a:root xmlns:a="urn:example">text</a:root>'
        doc = parse(xml)
        root = doc.document_element
        assert root.matches_name_ns("urn:example", "root") is True

    def test_no_match_wrong_ns(self):
        xml = '<a:root xmlns:a="urn:example">text</a:root>'
        doc = parse(xml)
        root = doc.document_element
        assert root.matches_name_ns("urn:other", "root") is False

    def test_no_match_wrong_name(self):
        xml = '<a:root xmlns:a="urn:example">text</a:root>'
        doc = parse(xml)
        root = doc.document_element
        assert root.matches_name_ns("urn:example", "other") is False

    def test_non_element_returns_false(self):
        doc = parse("<root>text</root>")
        text_node = doc.document_element.children[0]
        assert text_node.matches_name_ns("", "root") is False


class TestQNameMatches:
    """Tests for QName.matches."""

    def test_matches_local_only(self):
        q = QName("root")
        assert q.matches("root") is True
        assert q.matches("other") is False

    def test_matches_with_namespace(self):
        q = QName("root", namespace_uri="urn:example")
        assert q.matches("root", namespace_uri="urn:example") is True
        assert q.matches("root", namespace_uri="urn:other") is False
        assert q.matches("root") is False

    def test_matches_no_ns_on_ns_qname(self):
        q = QName("root", namespace_uri="urn:example")
        # No namespace_uri means None, should not match a QName that has a namespace
        assert q.matches("root") is False

    def test_matches_no_ns_on_local_qname(self):
        q = QName("root")
        assert q.matches("root") is True
        assert q.matches("root", namespace_uri="urn:example") is False


# ============================================================================
# Security limits (uppsala 0.4.0 hardening)
# ============================================================================


class TestSecurityLimits:
    def test_default_depth_blocks_deep_nesting(self):
        deep = "<a>" * 200 + "</a>" * 200
        with pytest.raises(XmlParseError):
            parse(deep)

    def test_max_depth_override_allows_deeper(self):
        deep = "<a>" * 200 + "</a>" * 200
        doc = parse(deep, max_depth=300)
        assert doc.document_element is not None
        assert doc.document_element.tag.local_name == "a"

    def test_max_depth_override_below_input_still_rejects(self):
        shallow = "<a><b/></a>"
        with pytest.raises(XmlParseError):
            parse(shallow, max_depth=1)

    def test_billion_laughs_blocked_by_default(self):
        billion_laughs = (
            "<!DOCTYPE lolz ["
            '<!ENTITY lol "lol">'
            '<!ENTITY lol1 "&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;">'
            '<!ENTITY lol2 "&lol1;&lol1;&lol1;&lol1;&lol1;&lol1;&lol1;&lol1;&lol1;&lol1;">'
            '<!ENTITY lol3 "&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;">'
            '<!ENTITY lol4 "&lol3;&lol3;&lol3;&lol3;&lol3;&lol3;&lol3;&lol3;&lol3;&lol3;">'
            '<!ENTITY lol5 "&lol4;&lol4;&lol4;&lol4;&lol4;&lol4;&lol4;&lol4;&lol4;&lol4;">'
            '<!ENTITY lol6 "&lol5;&lol5;&lol5;&lol5;&lol5;&lol5;&lol5;&lol5;&lol5;&lol5;">'
            '<!ENTITY lol7 "&lol6;&lol6;&lol6;&lol6;&lol6;&lol6;&lol6;&lol6;&lol6;&lol6;">'
            '<!ENTITY lol8 "&lol7;&lol7;&lol7;&lol7;&lol7;&lol7;&lol7;&lol7;&lol7;&lol7;">'
            '<!ENTITY lol9 "&lol8;&lol8;&lol8;&lol8;&lol8;&lol8;&lol8;&lol8;&lol8;&lol8;">'
            "]>"
            "<lolz>&lol9;</lolz>"
        )
        with pytest.raises(XmlParseError):
            parse(billion_laughs)

    def test_max_entity_expansion_override_rejects_smaller_payload(self):
        # Tiny payload that exceeds a 16-byte budget but not the default
        xml = (
            "<!DOCTYPE r ["
            '<!ENTITY a "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAA">'
            "]>"
            "<r>&a;</r>"
        )
        with pytest.raises(XmlParseError):
            parse(xml, max_entity_expansion=16)

    def test_xpath_depth_blocked_by_default(self):
        doc = parse("<r><x/></r>")
        # Default cap is DEFAULT_MAX_XPATH_DEPTH = 32
        deep = "(" * 64 + "/r" + ")" * 64
        ev = XPathEvaluator()
        with pytest.raises(XPathError):
            ev.evaluate(doc, deep)

    def test_xpath_depth_override_allows_deeper(self):
        doc = parse("<r><x/></r>")
        deep = "(" * 64 + "/r" + ")" * 64
        ev = XPathEvaluator(max_depth=128)
        result = ev.evaluate(doc, deep)
        assert isinstance(result, list)

    def test_regex_group_depth_blocked_by_default(self):
        # Default cap is DEFAULT_MAX_REGEX_GROUP_DEPTH = 64
        pattern = "(" * 80 + "x" + ")" * 80
        with pytest.raises(ValueError):
            XsdRegex(pattern)

    def test_regex_group_depth_override_allows_deeper(self):
        pattern = "(" * 80 + "x" + ")" * 80
        rx = XsdRegex(pattern, max_depth=128)
        assert rx.is_match("x") is True

    def test_regex_max_steps_caps_runtime(self):
        # A pattern that admits backtracking. With a tiny step budget the
        # matcher should bail out and return False rather than burning CPU.
        rx = XsdRegex("(a|aa)+b")
        text = "a" * 30  # no 'b', so no full match
        assert rx.is_match(text, max_steps=100) is False

    def test_constants_are_positive_ints(self):
        assert isinstance(pyuppsala.DEFAULT_MAX_DEPTH, int)
        assert pyuppsala.DEFAULT_MAX_DEPTH > 0
        assert isinstance(pyuppsala.DEFAULT_MAX_ENTITY_EXPANSION, int)
        assert pyuppsala.DEFAULT_MAX_ENTITY_EXPANSION > 0
        assert isinstance(pyuppsala.DEFAULT_MAX_XPATH_DEPTH, int)
        assert pyuppsala.DEFAULT_MAX_XPATH_DEPTH > 0
        assert isinstance(pyuppsala.DEFAULT_MAX_REGEX_GROUP_DEPTH, int)
        assert pyuppsala.DEFAULT_MAX_REGEX_GROUP_DEPTH > 0
        assert isinstance(pyuppsala.DEFAULT_MAX_REGEX_STEPS, int)
        assert pyuppsala.DEFAULT_MAX_REGEX_STEPS > 0
        # Constants introduced in uppsala 0.5.0.
        assert isinstance(pyuppsala.DEFAULT_MAX_ENTITY_DEPTH, int)
        assert pyuppsala.DEFAULT_MAX_ENTITY_DEPTH > 0
        assert isinstance(pyuppsala.DEFAULT_MAX_XPATH_NODE_VISITS, int)
        assert pyuppsala.DEFAULT_MAX_XPATH_NODE_VISITS > 0

    def test_xpath_node_visit_budget_caps_traversal(self):
        # A tiny per-evaluation node-visit budget should abort a traversal that
        # would otherwise visit many nodes, raising XPathError (anti-DoS knob
        # added in uppsala 0.5.0).
        big = "<r>" + "".join(f"<a>{i}</a>" for i in range(50)) + "</r>"
        doc = parse(big)
        ev = XPathEvaluator(max_node_visits=5)
        with pytest.raises(XPathError):
            ev.select(doc, "//a")

    def test_xpath_node_visit_default_allows_normal_traversal(self):
        # Without a tightened budget the same traversal succeeds.
        big = "<r>" + "".join(f"<a>{i}</a>" for i in range(50)) + "</r>"
        doc = parse(big)
        ev = XPathEvaluator()
        result = ev.select(doc, "//a")
        assert isinstance(result, list)
        assert len(result) == 50

    def test_comment_round_trip_injection_blocked(self):
        doc = Document.empty()
        root = doc.create_element("r")
        doc.append_child(doc.root, root)
        comment = doc.create_comment("bad --> injection")
        doc.append_child(root, comment)
        out = doc.to_xml()
        # Whatever sanitization is applied, the result must round-trip.
        reparsed = parse(out)
        assert reparsed.document_element.tag.local_name == "r"

    def test_pi_round_trip_injection_blocked(self):
        doc = Document.empty()
        root = doc.create_element("r")
        doc.append_child(doc.root, root)
        pi = doc.create_processing_instruction("target", "evil ?> bytes")
        doc.append_child(root, pi)
        out = doc.to_xml()
        reparsed = parse(out)
        assert reparsed.document_element.tag.local_name == "r"

    def test_cdata_round_trip_injection_blocked(self):
        doc = Document.empty()
        root = doc.create_element("r")
        doc.append_child(doc.root, root)
        cdata = doc.create_cdata("inner ]]> close")
        doc.append_child(root, cdata)
        out = doc.to_xml()
        reparsed = parse(out)
        assert reparsed.document_element.tag.local_name == "r"

    def test_parse_bytes_with_kwargs(self):
        # The kwargs branch of Document.from_bytes routes through the
        # Parser builder while still applying full encoding detection.
        doc = parse_bytes(b"<root/>", max_depth=200)
        assert doc.document_element.tag.local_name == "root"

    def test_parse_bytes_kwargs_preserve_utf16(self):
        # Regression: passing any keyword argument (including
        # namespace_aware=True, its default value) must not disable UTF-16
        # auto-detection. Previously the kwargs path did a lossy UTF-8
        # decode that mangled UTF-16 input.
        xml = "<root>héllo</root>"
        for data in (
            b"\xff\xfe" + xml.encode("utf-16-le"),  # UTF-16 LE BOM
            b"\xfe\xff" + xml.encode("utf-16-be"),  # UTF-16 BE BOM
            xml.encode("utf-16-le"),                 # UTF-16 LE, no BOM
            xml.encode("utf-16-be"),                 # UTF-16 BE, no BOM
        ):
            for kwargs in (
                {"namespace_aware": True},
                {"namespace_aware": False},
                {"max_depth": 64},
                {"max_entity_expansion": 999999},
            ):
                doc = parse_bytes(data, **kwargs)
                el = doc.document_element
                assert el.tag.local_name == "root"
                assert el.text_content == "héllo"
                # input_text must reflect the decoded source, not raw bytes.
                assert doc.input_text == xml

    def test_parse_bytes_utf16_odd_length_rejected(self):
        # An odd-length UTF-16 payload is malformed; it must be rejected
        # rather than silently truncating the trailing byte.
        good = b"\xff\xfe" + "<root/>".encode("utf-16-le")
        with pytest.raises((XmlParseError, XmlWellFormednessError)):
            parse_bytes(good + b"\x00")  # one extra byte -> odd body length

    def test_parse_bytes_namespace_aware_matches_default(self):
        # parse_bytes(data, namespace_aware=True) must behave identically to
        # parse_bytes(data) for a UTF-16 input (the reviewer's scenario).
        data = b"\xff\xfe" + "<root/>".encode("utf-16-le")
        assert (
            parse_bytes(data).document_element.tag.local_name
            == parse_bytes(data, namespace_aware=True).document_element.tag.local_name
            == "root"
        )

    def test_parse_bytes_kwargs_path_blocks_deep(self):
        deep = ("<a>" * 200 + "</a>" * 200).encode()
        # Default cap (128) blocks even via the bytes entry point.
        with pytest.raises(XmlParseError):
            parse_bytes(deep)
        # Override allows it through.
        doc = parse_bytes(deep, max_depth=300)
        assert doc.document_element is not None
        assert doc.document_element.tag.local_name == "a"

    def test_namespace_aware_false_disables_ns_processing(self):
        # With namespace processing disabled, the parser does not split
        # the prefix from the local name — the tag is the full prefixed
        # source string.
        xml = '<x:item xmlns:x="urn:ex"/>'
        doc = parse(xml, namespace_aware=False)
        tag = doc.document_element.tag
        # Either the local name carries the prefix, or the namespace_uri
        # is None (no resolution happened). Both prove ns processing was
        # skipped, in contrast to the default behavior below.
        assert tag.namespace_uri is None or "x:item" in tag.prefixed_name

        # Sanity check: with namespace_aware=True (default) the same
        # input resolves to the urn:ex namespace.
        doc2 = parse(xml)
        tag2 = doc2.document_element.tag
        assert tag2.namespace_uri == "urn:ex"
        assert tag2.local_name == "item"


class TestDoctype:
    """DOCTYPE preservation and serialization (uppsala 0.5.0)."""

    def test_doctype_system_preserved(self):
        doc = parse('<!DOCTYPE root SYSTEM "r.dtd"><root/>')
        assert doc.doctype == '<!DOCTYPE root SYSTEM "r.dtd">'

    def test_doctype_minimal_preserved(self):
        doc = parse("<!DOCTYPE html><root/>")
        assert doc.doctype == "<!DOCTYPE html>"

    def test_doctype_public_preserved(self):
        doc = parse('<!DOCTYPE root PUBLIC "-//id" "r.dtd"><root/>')
        assert doc.doctype == '<!DOCTYPE root PUBLIC "-//id" "r.dtd">'

    def test_doctype_absent_is_none(self):
        assert parse("<root/>").doctype is None

    def test_doctype_absent_for_constructed_document(self):
        assert Document.empty().doctype is None

    def test_to_xml_omits_doctype_by_default(self):
        doc = parse('<!DOCTYPE root SYSTEM "r.dtd"><root/>')
        # Default serialization does not re-emit the DTD.
        assert doc.to_xml() == "<root/>"
        assert doc.to_xml_with_options() == "<root/>"

    def test_to_xml_with_options_includes_doctype(self):
        doc = parse('<!DOCTYPE root SYSTEM "r.dtd"><root/>')
        out = doc.to_xml_with_options(include_doctype=True)
        assert out == '<!DOCTYPE root SYSTEM "r.dtd"><root/>'

    def test_include_doctype_noop_without_doctype(self):
        doc = parse("<root/>")
        assert doc.to_xml_with_options(include_doctype=True) == "<root/>"


# ============================================================================
# Opt-in DTD / entity hardening (defusedxml-style switches)
# ============================================================================


class TestForbidDtd:
    DOCTYPE_XML = '<!DOCTYPE root SYSTEM "r.dtd"><root/>'
    ENTITY_XML = '<!DOCTYPE root [ <!ENTITY x "y"> ]><root>&x;</root>'
    PARAM_ENTITY_XML = '<!DOCTYPE root [ <!ENTITY % p "<!ELEMENT root EMPTY>"> ]><root/>'
    ELEMENT_ONLY_DTD = "<!DOCTYPE root [ <!ELEMENT root EMPTY> ]><root/>"

    def test_defaults_still_parse_dtd_and_entities(self):
        # Both flags off (default): existing behavior is unchanged.
        assert parse(self.DOCTYPE_XML).document_element is not None
        assert parse(self.ENTITY_XML).document_element is not None

    def test_forbid_dtd_rejects_doctype(self):
        with pytest.raises(XmlParseError):
            parse(self.DOCTYPE_XML, forbid_dtd=True)

    def test_forbid_dtd_false_is_noop(self):
        assert parse(self.DOCTYPE_XML, forbid_dtd=False).document_element is not None

    def test_forbid_dtd_allows_dtd_free(self):
        assert parse("<root/>", forbid_dtd=True).document_element is not None

    def test_forbid_dtd_parse_bytes(self):
        with pytest.raises(XmlParseError):
            parse_bytes(self.DOCTYPE_XML.encode(), forbid_dtd=True)

    def test_forbid_entities_rejects_general_entity(self):
        with pytest.raises(XmlParseError):
            parse(self.ENTITY_XML, forbid_entities=True)

    def test_forbid_entities_rejects_parameter_entity(self):
        with pytest.raises(XmlParseError):
            parse(self.PARAM_ENTITY_XML, forbid_entities=True)

    def test_forbid_entities_allows_entity_free_dtd(self):
        # Narrower than forbid_dtd: an entity-free DTD is still accepted.
        doc = parse(self.ELEMENT_ONLY_DTD, forbid_entities=True)
        assert doc.document_element is not None

    def test_forbid_entities_parse_bytes(self):
        with pytest.raises(XmlParseError):
            parse_bytes(self.ENTITY_XML.encode(), forbid_entities=True)

    def test_document_constructor_kwargs(self):
        with pytest.raises(XmlParseError):
            Document(self.DOCTYPE_XML, forbid_dtd=True)
        with pytest.raises(XmlParseError):
            Document(self.ENTITY_XML, forbid_entities=True)

    def test_document_from_bytes_kwargs(self):
        with pytest.raises(XmlParseError):
            Document.from_bytes(self.DOCTYPE_XML.encode(), forbid_dtd=True)
        with pytest.raises(XmlParseError):
            Document.from_bytes(self.ENTITY_XML.encode(), forbid_entities=True)
        # Flags off / entity-free DTD still parse via this entry point.
        assert (
            Document.from_bytes(self.DOCTYPE_XML.encode()).document_element
            is not None
        )
        assert (
            Document.from_bytes(
                self.ELEMENT_ONLY_DTD.encode(), forbid_entities=True
            ).document_element
            is not None
        )


# ============================================================================
# GIL release (Python::detach) on heavy native operations
# ============================================================================


class TestGilRelease:
    """Smoke tests that parse/serialize release the GIL.

    The native parse/XSLT/XSD/serialize paths run under ``Python::detach``,
    so two Python threads doing that work should genuinely overlap on a
    multi-core machine. Timing assertions use generous margins to stay
    robust on loaded CI hosts; the functional assertions (correct results
    from concurrent threads) are the hard gate.
    """

    @staticmethod
    def _big_xml(n=4000):
        # ~1.5 MB of namespaced elements, enough for a measurable parse.
        items = "".join(
            f'<item id="i{i}"><name>entry {i}</name><value>{i * 7}</value></item>'
            for i in range(n)
        )
        return f'<root xmlns="urn:bench">{items}</root>'

    def test_concurrent_parse_correctness(self):
        # Hard gate: N threads parsing concurrently all produce valid docs.
        import threading

        xml = self._big_xml()
        results = [None] * 4

        def work(idx):
            doc = parse(xml)
            results[idx] = len(doc.document_element.children)

        threads = [threading.Thread(target=work, args=(i,)) for i in range(4)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        assert results == [4000] * 4

    def test_parse_releases_gil_wallclock_overlap(self):
        # Soft gate: two threads parsing together should be faster than the
        # same two parses run back-to-back. Skipped on single-core machines.
        import os
        import threading
        import time

        # Count CPUs actually available to this process (cgroups / affinity can
        # constrain it below the host total); fall back to the host count.
        try:
            available_cpus = len(os.sched_getaffinity(0))
        except AttributeError:  # sched_getaffinity is not on every platform
            available_cpus = os.cpu_count() or 1
        if available_cpus < 2:
            pytest.skip("needs >= 2 CPUs to observe GIL-released overlap")

        xml = self._big_xml(8000)
        reps = 3

        def one_parse():
            parse(xml)

        # Warm up (allocator, code paths).
        one_parse()

        serial = time.perf_counter()
        for _ in range(2 * reps):
            one_parse()
        serial = time.perf_counter() - serial

        def worker():
            for _ in range(reps):
                one_parse()

        threaded = time.perf_counter()
        a = threading.Thread(target=worker)
        b = threading.Thread(target=worker)
        a.start()
        b.start()
        a.join()
        b.join()
        threaded = time.perf_counter() - threaded

        # With the GIL held during parse this ratio is ~1.0 (or worse); with
        # it released it approaches 0.5 on an idle 2+ core machine. 0.9 keeps
        # the check robust against noisy hosts while still catching a
        # reintroduced GIL hold.
        #
        # Wall-clock gates are inherently non-deterministic on shared/loaded CI
        # hosts, so this is NON-GATING by default: on a slow-overlap result it
        # skips rather than fails. Set PYUPPSALA_TIMING_TESTS=1 to enforce it
        # (e.g. on a dedicated perf box). The concurrency *correctness* tests
        # in this class are the hard gate.
        ratio = threaded / serial if serial else 1.0
        msg = (
            f"threaded parse showed no overlap: {threaded:.3f}s vs "
            f"serial {serial:.3f}s (ratio {ratio:.2f})"
        )
        if os.environ.get("PYUPPSALA_TIMING_TESTS"):
            assert threaded < serial * 0.9, msg
        elif not threaded < serial * 0.9:
            pytest.skip(msg + " -- set PYUPPSALA_TIMING_TESTS=1 to enforce")

    def test_concurrent_serialize_correctness(self):
        import threading

        doc = parse(self._big_xml(2000))
        outs = [None] * 4

        def work(idx):
            outs[idx] = doc.to_xml()

        threads = [threading.Thread(target=work, args=(i,)) for i in range(4)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        assert all(o == outs[0] for o in outs)
        assert outs[0].count("<item") == 2000


# ============================================================================
# parse_many -- parallel batch parsing
# ============================================================================


class TestParseMany:
    def test_empty_batch(self):
        assert pyuppsala.parse_many([]) == []

    def test_mixed_str_and_bytes(self):
        docs = pyuppsala.parse_many(["<a/>", b"<b/>", "<c>x</c>"])
        assert [d.document_element.tag.local_name for d in docs] == ["a", "b", "c"]

    def test_errors_returned_in_place_not_raised(self):
        results = pyuppsala.parse_many(["<ok/>", "<broken", "<ok2/>"])
        assert results[0].document_element.tag.local_name == "ok"
        assert isinstance(results[1], Exception)
        assert results[2].document_element.tag.local_name == "ok2"

    def test_order_is_input_order(self):
        # Mix sizes so work-stealing would reorder completion; results must
        # still align with the inputs.
        big = "<r>" + "<x/>" * 5000 + "</r>"
        results = pyuppsala.parse_many([big, "<a/>", big, "<b/>"], max_threads=4)
        assert results[1].document_element.tag.local_name == "a"
        assert results[3].document_element.tag.local_name == "b"
        assert len(results[0].document_element.children) == 5000

    def test_parse_kwargs_apply_to_every_item(self):
        dt = '<!DOCTYPE r><r/>'
        results = pyuppsala.parse_many([dt, dt], forbid_dtd=True)
        assert all(isinstance(r, Exception) for r in results)

    def test_utf16_bytes_auto_detected(self):
        data = '<r>héllo</r>'.encode("utf-16")
        (doc,) = pyuppsala.parse_many([data])
        assert doc.document_element.text_content == "héllo"

    def test_single_thread_matches_default(self):
        xmls = [f"<n{i}/>" for i in range(20)]
        a = pyuppsala.parse_many(xmls, max_threads=1)
        b = pyuppsala.parse_many(xmls)
        assert [d.to_xml() for d in a] == [d.to_xml() for d in b]


# ============================================================================
# fetch_many / fetch_and_parse_many (feature "net")
# ============================================================================


@pytest.mark.skipif(
    not pyuppsala._HAS_NET,
    reason="native fetch APIs require the default-on 'net' feature "
    "(absent in a --no-default-features build)",
)
class TestFetchMany:
    """Exercises the native fetch against a local in-process HTTP server."""

    @staticmethod
    def _server(handler_map):
        import http.server
        import threading

        class H(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                body, status, ctype = handler_map.get(
                    self.path, (b"not found", 404, "text/plain")
                )
                self.send_response(status)
                self.send_header("Content-Type", ctype)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *a):
                pass

        srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        return srv, f"http://127.0.0.1:{srv.server_address[1]}"

    def test_fetch_many_basics(self):
        srv, base = self._server(
            {
                "/a.xml": (b"<a/>", 200, "application/xml"),
                "/missing": (b"nope", 404, "text/plain"),
            }
        )
        try:
            res = pyuppsala.fetch_many(
                [f"{base}/a.xml", f"{base}/missing", "http://127.0.0.1:1/refused"],
                max_threads=3,
                timeout=5.0,
            )
            assert res[0].status == 200 and res[0].body == b"<a/>"
            assert "application/xml" in res[0].headers["content-type"]
            assert res[0].elapsed_ms >= 0
            # Non-2xx is a result, not an error (pyFF checks statuses itself).
            assert res[1].status == 404
            # Connection failure is an in-place exception object.
            assert isinstance(res[2], Exception)
        finally:
            srv.shutdown()

    def test_fetch_and_parse_many(self):
        srv, base = self._server(
            {
                "/ok.xml": (b"<r><c/></r>", 200, "application/xml"),
                "/bad.xml": (b"<broken", 200, "application/xml"),
            }
        )
        try:
            res = pyuppsala.fetch_and_parse_many(
                [f"{base}/ok.xml", f"{base}/bad.xml"], timeout=5.0
            )
            fr, doc = res[0]
            assert fr.status == 200
            assert doc.document_element.tag.local_name == "r"
            assert isinstance(res[1], Exception)  # parse failure, in place
        finally:
            srv.shutdown()

    def test_file_url(self, tmp_path):
        p = tmp_path / "f.xml"
        p.write_bytes(b"<f/>")
        res = pyuppsala.fetch_many([f"file://{p}"])
        assert res[0].status == 200 and res[0].body == b"<f/>"
        ((fr, doc),) = pyuppsala.fetch_and_parse_many([f"file://{p}"])
        assert doc.document_element.tag.local_name == "f"

    def test_file_url_max_body_cap_is_per_item_error(self, tmp_path):
        """file:// reads must enforce the same max_body cap as HTTP bodies."""
        big = tmp_path / "big.xml"
        small = tmp_path / "small.xml"
        big.write_bytes(b"<r>" + b"x" * 4096 + b"</r>")
        small.write_bytes(b"<s/>")

        res = pyuppsala.fetch_many(
            [f"file://{big}", f"file://{small}"],
            max_body=len(b"<s/>"),
        )
        assert isinstance(res[0], Exception)
        assert "max_body" in str(res[0])
        assert res[1].status == 200 and res[1].body == b"<s/>"

        parsed = pyuppsala.fetch_and_parse_many(
            [f"file://{big}", f"file://{small}"],
            max_body=len(b"<s/>"),
        )
        assert isinstance(parsed[0], Exception)
        assert "max_body" in str(parsed[0])
        fr, doc = parsed[1]
        assert fr.status == 200
        assert doc.document_element.tag.local_name == "s"

    def test_empty_batch(self):
        # An empty URL list is a no-op: no threads, no results, no error.
        assert pyuppsala.fetch_many([]) == []
        assert pyuppsala.fetch_and_parse_many([]) == []

    def test_bad_float_knobs_raise_valueerror(self):
        # Negative / NaN / inf / absurd timeout values would panic inside
        # Duration::from_secs_f64; they must surface as ValueError instead,
        # from both entrypoints.
        import math

        for kw in (
            {"timeout": -1.0},
            {"timeout": math.nan},
            {"connect_timeout": math.inf},
            {"retry_backoff": -0.5},
            {"timeout": 1e30},
        ):
            with pytest.raises(ValueError):
                pyuppsala.fetch_many(["http://127.0.0.1:1/x"], **kw)
            with pytest.raises(ValueError):
                pyuppsala.fetch_and_parse_many(["http://127.0.0.1:1/x"], **kw)

    def test_max_body_cap_is_per_item_error(self):
        # A body over max_body fails only that item; smaller items succeed.
        # (The default cap is 128 MiB; use a tiny override to exercise it.)
        srv, base = self._server(
            {
                "/big.xml": (b"<r>" + b"x" * 4096 + b"</r>", 200, "application/xml"),
                "/small.xml": (b"<s/>", 200, "application/xml"),
            }
        )
        try:
            res = pyuppsala.fetch_many(
                [f"{base}/big.xml", f"{base}/small.xml"],
                timeout=5.0,
                max_body=1024,
            )
            assert isinstance(res[0], Exception)
            assert res[1].status == 200 and res[1].body == b"<s/>"
        finally:
            srv.shutdown()

    def test_decode_error_detail_preserved(self, tmp_path):
        # A body that fails text decoding must surface the decoder's real
        # message (not a generic "not valid XML text"), attached to the URL.
        p = tmp_path / "bad.xml"
        # UTF-16 LE BOM followed by an odd number of payload bytes: the
        # decoder reports "Invalid UTF-16 LE: odd number of bytes".
        p.write_bytes(b"\xff\xfe<\x00r")
        (err,) = pyuppsala.fetch_and_parse_many([f"file://{p}"])
        assert isinstance(err, Exception)
        msg = str(err)
        assert str(p) in msg
        assert "odd number of bytes" in msg


class TestStreamC14nLockingAndErrors:
    """Regression tests for `Document._stream_c14n` locking, re-entrancy, and error mapping."""

    def test_reentrant_callback_mutation_raises_instead_of_deadlocking(self):
        """Mutating a Document from inside its own `_stream_c14n` callback must
        raise RuntimeError instead of self-deadlocking on the held read guard."""
        doc = pyuppsala.parse("<root><a>1</a><b>2</b><!-- c --></root>")

        def mutate_via_create(_chunk):
            doc.create_element("x")

        with pytest.raises(RuntimeError, match="Cannot mutate Document"):
            doc._stream_c14n(mutate_via_create)

        def mutate_via_prepend(_chunk):
            doc._prepend_fragment_xml("<x/>")

        with pytest.raises(RuntimeError, match="Cannot mutate Document"):
            doc._stream_c14n(mutate_via_prepend)

        def mutate_via_postprocess(_chunk):
            doc.postprocess_parse_options(True, False, False)

        with pytest.raises(RuntimeError, match="Cannot mutate Document"):
            doc._stream_c14n(mutate_via_postprocess)

        # Document must remain intact and usable after rejected callbacks.
        chunks = []
        doc._stream_c14n(chunks.append)
        assert b"".join(chunks) == b"<root><a>1</a><b>2</b></root>"

    def test_reentrant_callback_read_succeeds_even_with_waiting_writer(self):
        """Reading the Document from inside its own `_stream_c14n` callback
        must succeed without deadlocking even while another thread waits to write."""
        import threading

        xml = "<root>" + "".join(f"<item id='i{i}'>v{i}</item>" for i in range(400)) + "</root>"
        doc = pyuppsala.parse(xml)
        in_callback = threading.Event()
        writer_started = threading.Event()
        writer_done = threading.Event()
        errors = []

        def writer():
            in_callback.wait(timeout=5.0)
            writer_started.set()
            try:
                doc.create_element("added")
            except BaseException as exc:
                errors.append(exc)
            finally:
                writer_done.set()

        t = threading.Thread(target=writer)
        t.start()
        try:
            chunks = []

            def cb(chunk):
                chunks.append(chunk)
                if len(chunks) == 1:
                    in_callback.set()
                    writer_started.wait(timeout=5.0)
                    # Give the writer thread a moment to contend on the lock
                    # and set WRITER_WAITING; re-entrant reads on this thread
                    # must still succeed.
                    import time

                    time.sleep(0.01)
                    assert doc.document_element.tag.local_name == "root"

            doc._stream_c14n(cb)
        finally:
            t.join(timeout=5.0)

        assert not t.is_alive(), "writer thread deadlocked with _stream_c14n"
        assert writer_done.is_set()
        assert not errors, f"unexpected writer errors: {errors!r}"
        assert b"".join(chunks).startswith(b"<root>")

    def test_concurrent_stream_c14n_readers_and_writers_no_deadlock_or_lost_wakeup(self):
        """Concurrent `_stream_c14n` streamers (holding detached read guards and
        re-acquiring the GIL for callbacks) racing with GIL-holding writers must
        never deadlock or lose condvar wakeups."""
        import threading

        xml = "<root>" + "".join(f"<n id='x{i}'>hello</n>" for i in range(200)) + "</root>"
        doc = pyuppsala.parse(xml)
        errors = []

        def streamer():
            try:
                for _ in range(15):
                    total = 0

                    def sink(chunk):
                        nonlocal total
                        total += len(chunk)

                    doc._stream_c14n(sink)
                    assert total > 0
            except BaseException as exc:
                errors.append(exc)

        def writer():
            try:
                for _ in range(30):
                    doc.create_element("tmp")
            except BaseException as exc:
                errors.append(exc)

        threads = [threading.Thread(target=streamer) for _ in range(3)] + [
            threading.Thread(target=writer) for _ in range(2)
        ]
        for t in threads:
            t.start()
        for t in threads:
            t.join(timeout=15.0)
            assert not t.is_alive(), "thread deadlocked under concurrent stream_c14n + writes"
        assert not errors, f"unexpected concurrent errors: {errors!r}"

    def test_stream_c14n_error_mapping(self):
        """`_stream_c14n` maps Uppsala `C14nStreamError` variants to typed Python exceptions."""
        rel_doc = pyuppsala.parse('<root xmlns="relative/uri"/>')
        with pytest.raises(pyuppsala.XmlNamespaceError):
            rel_doc._stream_c14n(lambda _c: None)

        dtd_doc = pyuppsala.parse("<!DOCTYPE root><root/>")
        with pytest.raises(ValueError, match="DOCTYPE"):
            dtd_doc._stream_c14n(lambda _c: None)

    def test_cross_document_import_while_streaming_and_mutating(self):
        """Multi-document lock acquisition (`import_subtree`) must keep both
        documents atomically tracked when either has an active detached operation,
        preventing concurrent untracked access or deadlocks."""
        import threading

        xml = "<root>" + "".join(f"<n id='x{i}'>v{i}</n>" for i in range(150)) + "</root>"
        doc_a = pyuppsala.parse(xml)
        doc_b = pyuppsala.parse(xml)
        node_a = doc_a.document_element.first_child
        node_b = doc_b.document_element.first_child
        errors = []

        def streamer(doc):
            try:
                for _ in range(12):
                    total = 0

                    def sink(chunk):
                        nonlocal total
                        total += len(chunk)

                    doc._stream_c14n(sink)
                    assert total > 0
            except BaseException as exc:
                errors.append(exc)

        def importer(src_node, dst_doc):
            try:
                for _ in range(20):
                    cloned = dst_doc.import_subtree(src_node, inherit_ns=True)
                    dst_doc.append_child(dst_doc.document_element, cloned)
            except BaseException as exc:
                errors.append(exc)

        def mutator(doc):
            try:
                for _ in range(30):
                    el = doc.create_element("extra")
                    doc.append_child(doc.document_element, el)
            except BaseException as exc:
                errors.append(exc)

        # Exercise both `(doc_a -> doc_b)` and `(doc_b -> doc_a)` directions so
        # both `Arc` address orderings in `lock_read_write_gil` are covered.
        threads = [
            threading.Thread(target=streamer, args=(doc_a,)),
            threading.Thread(target=streamer, args=(doc_b,)),
            threading.Thread(target=importer, args=(node_a, doc_b)),
            threading.Thread(target=importer, args=(node_b, doc_a)),
            threading.Thread(target=mutator, args=(doc_a,)),
            threading.Thread(target=mutator, args=(doc_b,)),
        ]
        for t in threads:
            t.start()
        for t in threads:
            t.join(timeout=15.0)
            assert not t.is_alive(), "thread deadlocked during concurrent multi-doc import"
        assert not errors, f"unexpected multi-doc errors: {errors!r}"

    def test_parse_bytes_invalid_utf8_reports_full_buffer_offset(self):
        """AVX2 UTF-8 validation must report byte offsets relative to the full
        input rather than the failing non-ASCII subslice."""
        # 3 bytes ("<r>") + 64 ASCII bytes -> invalid 0xFF at byte index 67.
        payload = b"<r>" + b"a" * 64 + b"\xff</r>"
        with pytest.raises(pyuppsala.XmlWellFormednessError) as exc_info:
            pyuppsala.parse_bytes(payload)
        assert "index 67" in str(exc_info.value), str(exc_info.value)

        # Valid 2-byte UTF-8 followed by 64 ASCII bytes -> invalid 0xFF at index 69.
        mixed = b"<r>\xc3\xa9" + b"a" * 64 + b"\xff</r>"
        with pytest.raises(pyuppsala.XmlWellFormednessError) as exc_info2:
            pyuppsala.parse_bytes(mixed)
        assert "index 69" in str(exc_info2.value), str(exc_info2.value)

        # UTF-8 BOM stripped + 64 ASCII bytes -> invalid 0xFF at index 64.
        bom_payload = b"\xef\xbb\xbf" + b"a" * 64 + b"\xff"
        with pytest.raises(pyuppsala.XmlWellFormednessError) as exc_info3:
            pyuppsala.parse_bytes(bom_payload)
        assert "index 64" in str(exc_info3.value), str(exc_info3.value)

    def test_concurrent_streaming_callbacks_cross_import_never_deadlock(self):
        """Two documents streaming concurrently whose callbacks each import
        their source node into the other document must never deadlock: the
        out-of-order nested acquisition fails fast with RuntimeError while the
        canonical-order acquisition completes cleanly."""
        import threading

        xml = "<root>" + "".join(f"<n id='x{i}'>payload-{i}</n>" for i in range(40)) + "</root>"
        doc_a = pyuppsala.parse(xml)
        doc_b = pyuppsala.parse(xml)
        node_a = doc_a.document_element.first_child
        node_b = doc_b.document_element.first_child

        barrier = threading.Barrier(2)
        outcomes = {}

        def run_stream(label, src_doc, src_node, dst_doc):
            did_import = False

            def sink(_chunk):
                nonlocal did_import
                if did_import:
                    return
                did_import = True
                barrier.wait(timeout=5.0)
                cloned = dst_doc.import_subtree(src_node, inherit_ns=True)
                dst_doc.append_child(dst_doc.document_element, cloned)

            try:
                src_doc._stream_c14n(sink)
                outcomes[label] = ("ok", None)
            except RuntimeError as exc:
                outcomes[label] = ("runtime_error", str(exc))
            except BaseException as exc:
                outcomes[label] = ("unexpected", repr(exc))

        t1 = threading.Thread(target=run_stream, args=("a->b", doc_a, node_a, doc_b))
        t2 = threading.Thread(target=run_stream, args=("b->a", doc_b, node_b, doc_a))
        t1.start()
        t2.start()
        t1.join(timeout=10.0)
        t2.join(timeout=10.0)
        assert not t1.is_alive(), "t1 deadlocked on nested cross-document import"
        assert not t2.is_alive(), "t2 deadlocked on nested cross-document import"

        kinds = sorted(v[0] for v in outcomes.values())
        assert kinds == ["ok", "runtime_error"], f"unexpected outcomes: {outcomes!r}"
        err_msg = next(msg for kind, msg in outcomes.values() if kind == "runtime_error")
        assert "canonical lock order" in err_msg

        # Both documents remain intact and usable after the rejected cycle.
        assert len(doc_a.to_xml()) > 0
        assert len(doc_b.to_xml()) > 0

    def test_concurrent_streaming_callbacks_etree_append_never_deadlock(self):
        """Opposite `_stream_c14n` callbacks calling `etree._Element.append()`
        with live child proxies (exercising both `lock_read_write_gil` and
        `lock_two_read_gil` during `repoint_subtree_ids`) must never deadlock."""
        import threading
        from pyuppsala import etree as ET

        xml = "<root>" + "".join(f"<item><child>{i}</child></item>" for i in range(20)) + "</root>"
        root_a = ET.fromstring(xml)
        root_b = ET.fromstring(xml)
        # Keep live child proxies so repoint_subtree_ids takes the multi-proxy path.
        item_a = root_a[0]
        child_a = item_a[0]
        item_b = root_b[0]
        child_b = item_b[0]
        assert child_a.text == "0" and child_b.text == "0"

        barrier = threading.Barrier(2)
        outcomes = {}

        def run_stream(label, src_root, src_item, dst_root):
            did_append = False

            def sink(_chunk):
                nonlocal did_append
                if did_append:
                    return
                did_append = True
                barrier.wait(timeout=5.0)
                dst_root.append(src_item)

            try:
                src_root._holder.doc._stream_c14n(sink)
                outcomes[label] = ("ok", None)
            except RuntimeError as exc:
                outcomes[label] = ("runtime_error", str(exc))
            except BaseException as exc:
                outcomes[label] = ("unexpected", repr(exc))

        t1 = threading.Thread(target=run_stream, args=("a->b", root_a, item_a, root_b))
        t2 = threading.Thread(target=run_stream, args=("b->a", root_b, item_b, root_a))
        t1.start()
        t2.start()
        t1.join(timeout=10.0)
        t2.join(timeout=10.0)
        assert not t1.is_alive(), "t1 deadlocked on nested etree append"
        assert not t2.is_alive(), "t2 deadlocked on nested etree append"

        # Note: even the winning direction will raise RuntimeError on the
        # post-import detach from `src_root` (since `src_item` has a parent in
        # the currently streaming document), so both outcomes are RuntimeError
        # or one ok + one RuntimeError, and NEVER a deadlock or unexpected error.
        for label, (kind, detail) in outcomes.items():
            assert kind in ("ok", "runtime_error"), f"{label} failed unexpectedly: {detail}"

    def test_concurrent_streaming_callbacks_lock_two_read_never_deadlock(self, wait_for_contention):
        """Opposite `_stream_c14n` callbacks calling `repoint_subtree` (which
        uses `lock_two_read_gil`) while writers install `WRITER_WAITING` on
        both documents must reject the out-of-order nested read instead of
        deadlocking."""
        import threading
        from pyuppsala import etree as ET

        xml = "<root><a><b/></a></root>"
        root_a = ET.fromstring(xml)
        root_b = ET.fromstring(xml)
        # Keep >=2 live proxies per holder so repoint_subtree enters lock_two_read_gil.
        _keep_a = (root_a, root_a[0])
        _keep_b = (root_b, root_b[0])
        doc_a = root_a._holder.doc
        doc_b = root_b._holder.doc
        # Snapshot nodes before streaming so neither callback races on repointing.
        node_a = root_a._node
        node_b = root_b._node
        holder_a = root_a._holder
        holder_b = root_b._holder

        in_stream_barrier = threading.Barrier(3)
        writers_ready = threading.Event()
        outcomes = {}
        writer_errors = []

        def run_stream(label, src_doc, src_h, dst_h, s_node, d_node):
            called = False

            def sink(_chunk):
                nonlocal called
                if called:
                    return
                called = True
                in_stream_barrier.wait(timeout=5.0)
                assert writers_ready.wait(timeout=10.0)
                src_h.repoint_subtree(dst_h, s_node, d_node)

            try:
                src_doc._stream_c14n(sink)
                outcomes[label] = ("ok", None)
            except RuntimeError as exc:
                outcomes[label] = ("runtime_error", str(exc))
            except BaseException as exc:
                outcomes[label] = ("unexpected", repr(exc))

        def contending_writer(doc):
            try:
                doc.create_element("contend")
            except BaseException as exc:
                writer_errors.append(exc)

        t1 = threading.Thread(
            target=run_stream, args=("a->b", doc_a, holder_a, holder_b, node_a, node_b)
        )
        t2 = threading.Thread(
            target=run_stream, args=("b->a", doc_b, holder_b, holder_a, node_b, node_a)
        )
        t1.start()
        t2.start()

        # Start writers on both docs once both streams are active, then let callbacks proceed.
        in_stream_barrier.wait(timeout=5.0)
        tw1 = threading.Thread(target=contending_writer, args=(doc_a,))
        tw2 = threading.Thread(target=contending_writer, args=(doc_b,))
        tw1.start()
        tw2.start()
        try:
            wait_for_contention(doc_a, 2)
            wait_for_contention(doc_b, 2)
        finally:
            writers_ready.set()

        for t in (t1, t2, tw1, tw2):
            t.join(timeout=10.0)
            assert not t.is_alive(), "thread deadlocked in nested lock_two_read_gil"

        assert not writer_errors, f"writer errors: {writer_errors!r}"
        for label, (kind, detail) in outcomes.items():
            assert kind in ("ok", "runtime_error"), f"{label} failed unexpectedly: {detail}"
        assert any(kind == "runtime_error" and "canonical lock order" in detail for kind, detail in outcomes.values()), (
            f"expected out-of-order lock_two_read_gil rejection, got: {outcomes!r}"
        )
        assert _keep_a and _keep_b

    def test_single_thread_streaming_callback_cross_doc_import_succeeds(self):
        """Uncontended cross-document imports from a single-threaded
        `_stream_c14n` callback must succeed in both address directions without
        spurious lock-order errors."""
        doc_a = pyuppsala.parse("<a_root><x>1</x></a_root>")
        doc_b = pyuppsala.parse("<b_root><y>2</y></b_root>")
        node_a = doc_a.document_element.first_child
        node_b = doc_b.document_element.first_child

        for src_doc, src_node, dst_doc in ((doc_a, node_a, doc_b), (doc_b, node_b, doc_a)):
            imported = []

            def sink(_chunk):
                if not imported:
                    imported.append(dst_doc.import_subtree(src_node, inherit_ns=True))

            src_doc._stream_c14n(sink)
            assert len(imported) == 1
            dst_doc.append_child(dst_doc.document_element, imported[0])

        assert "<x>1</x>" in doc_b.to_xml()
        assert "<y>2</y>" in doc_a.to_xml()


class TestUppsala0123Features:
    def test_compact_attribute_edit_and_remove_preserves_source_positions(self):
        doc = parse('<root a="1" b="2"><child>hi</child></root>')
        root = doc.document_element
        child = root.first_child
        orig_range = child.source_range
        assert orig_range is not None

        assert root.set_attribute("a", "updated") == "1"
        assert root.get_attribute("a") == "updated"
        assert root.set_attribute("c", "3") is None
        assert root.get_attribute("c") == "3"
        assert root.remove_attribute("b") == "2"
        assert root.get_attribute("b") is None
        assert root.remove_attribute("missing") is None
        assert child.source_range == orig_range
        assert doc.to_xml() == '<root a="updated" c="3"><child>hi</child></root>'

    def test_xsd_validator_options_at_construction(self, tmp_path):
        schema_xml = (
            '<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema">'
            '<xs:element name="url" type="xs:anyURI" default="https://example.org/a b"/>'
            "</xs:schema>"
        )
        with pytest.raises(XsdValidationError):
            XsdValidator(schema_xml)

        v = XsdValidator(schema_xml, lenient=True)
        assert v.is_valid_str("<url/>") is True
        assert v.is_valid_str("<url>https://example.org/c d</url>") is True

        schema_path = tmp_path / "lenient.xsd"
        schema_path.write_text(schema_xml, encoding="utf-8")
        v_file = XsdValidator.from_file(schema_xml, str(schema_path), lenient=True)
        assert v_file.is_valid_str("<url/>") is True

    def test_xsd_duplicate_import_hint_ignored(self, tmp_path):
        # uppsala 0.12.3 ADR 0034: subsequent xs:import hints for the same
        # namespace are ignored after the first successful import.
        first = tmp_path / "first.xsd"
        first.write_text(
            '<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema" targetNamespace="urn:shared">'
            '<xs:element name="item" type="xs:string"/>'
            "</xs:schema>",
            encoding="utf-8",
        )
        second = tmp_path / "second.xsd"
        second.write_text(
            '<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema" targetNamespace="urn:shared">'
            '<xs:element name="item" type="xs:string"/>'
            "</xs:schema>",
            encoding="utf-8",
        )
        main_schema = (
            '<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema" '
            'xmlns:s="urn:shared" targetNamespace="urn:main" elementFormDefault="qualified">'
            '<xs:import namespace="urn:shared" schemaLocation="first.xsd"/>'
            '<xs:import namespace="urn:shared" schemaLocation="second.xsd"/>'
            '<xs:element name="root"><xs:complexType><xs:sequence>'
            '<xs:element ref="s:item"/>'
            "</xs:sequence></xs:complexType></xs:element>"
            "</xs:schema>"
        )
        main_path = tmp_path / "main.xsd"
        main_path.write_text(main_schema, encoding="utf-8")
        validator = XsdValidator.from_file(main_schema, str(main_path))
        assert validator.is_valid_str(
            '<root xmlns="urn:main" xmlns:s="urn:shared"><s:item>ok</s:item></root>'
        ) is True
