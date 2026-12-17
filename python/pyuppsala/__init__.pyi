"""Type stubs for pyuppsala - Python bindings for the Uppsala XML library."""

from __future__ import annotations

from typing import Callable, Iterable, Iterator, Mapping, Optional, Union

# Exceptions

class XmlParseError(Exception): ...
class XmlWellFormednessError(Exception): ...
class XmlNamespaceError(Exception): ...
class XPathError(Exception): ...
class XsdValidationError(Exception): ...

# Classes

class QName:
    """A qualified XML name with optional XML-compatible namespace URI and prefix."""

    def __init__(
        self,
        local_name: str,
        namespace_uri: Optional[str] = None,
        prefix: Optional[str] = None,
    ) -> None: ...
    @property
    def local_name(self) -> str: ...
    @property
    def namespace_uri(self) -> Optional[str]: ...
    @property
    def prefix(self) -> Optional[str]: ...
    @property
    def prefixed_name(self) -> str: ...
    def matches(
        self, local_name: str, namespace_uri: Optional[str] = None
    ) -> bool:
        """Check whether this QName matches the given local name and optional namespace URI."""
        ...
    def __repr__(self) -> str: ...
    def __str__(self) -> str: ...
    def __eq__(self, other: QName) -> bool: ...
    def __hash__(self) -> int: ...

class Attribute:
    """An XML attribute with a qualified name and string value."""

    @property
    def name(self) -> QName: ...
    @property
    def value(self) -> str: ...
    def __repr__(self) -> str: ...
    def __str__(self) -> str: ...

class Node:
    """A node within an XML document.

    Nodes are lightweight handles - the actual data lives inside the Document.
    Do not use a Node after its parent Document has been garbage collected.
    """

    @property
    def kind(self) -> str:
        """The kind of this node: "document", "element", "text",
        "comment", "processing_instruction", "cdata", or "attribute"."""
        ...
    @property
    def tag(self) -> Optional[QName]:
        """The tag name for element nodes, or None for other kinds."""
        ...
    def clark_tag(self) -> Optional[str]:
        """The element tag in Clark notation, or None for non-element nodes."""
        ...
    @property
    def text(self) -> Optional[str]:
        """The text content for text/comment/cdata nodes, or None."""
        ...
    @property
    def text_content(self) -> str:
        """Recursively collected text content of this node and all descendants."""
        ...
    @property
    def element_text(self) -> Optional[str]:
        """The text of the first Text or CDATA child, or None.

        Fast, zero-copy way to get the text content of simple elements
        like ``<name>value</name>``. Unlike ``text_content``, this does not recurse.
        """
        ...
    @property
    def attribute_value(self) -> Optional[str]:
        """For an attribute node (e.g. from an XPath ``@name`` / attribute-axis
        selection), the attribute's string value; ``None`` for every other node
        kind.
        """
        ...
    @property
    def attributes(self) -> list[Attribute]:
        """The list of attributes for element nodes."""
        ...
    @property
    def parent(self) -> Optional[Node]:
        """The parent node, or None for the root."""
        ...
    @property
    def children(self) -> list[Node]:
        """The child nodes of this node."""
        ...
    def content_children(self) -> list[Node]:
        """Element/comment/processing-instruction children, excluding text and CDATA."""
        ...
    @property
    def node_id(self) -> int:
        """A stable integer identity for this node within its Document."""
        ...
    def content_child_count(self) -> int:
        """Number of element/comment/PI children, counted without materialising them."""
        ...
    def leading_text_run(self) -> Optional[str]:
        """The contiguous leading Text/CDATA run used by etree ``.text``."""
        ...
    def tail_text_run(self) -> Optional[str]:
        """The contiguous following Text/CDATA run used by etree ``.tail``."""
        ...
    def iter_descendants(self, tag: Optional[str] = None) -> Iterator[Node]:
        """Lazy pre-order descendant iterator over this node and its subtree.

        The tree walk and tag matching run natively. ``tag`` follows lxml:
        ``None`` yields elements/comments/PIs, ``"*"`` yields elements only, and
        a Clark-notation name (``"{ns}local"`` or ``"local"``) yields matching
        elements. The node itself is included when it qualifies.
        """
        ...
    @property
    def first_child(self) -> Optional[Node]:
        """The first child node, or None."""
        ...
    @property
    def last_child(self) -> Optional[Node]:
        """The last child node, or None."""
        ...
    @property
    def next_sibling(self) -> Optional[Node]:
        """The next sibling node, or None."""
        ...
    @property
    def previous_sibling(self) -> Optional[Node]:
        """The previous sibling node, or None."""
        ...
    @property
    def namespace_declarations(self) -> list[tuple[Optional[str], str]]:
        """Namespace declarations attached to this element; prefix is None for the default."""
        ...
    def nsmap(self) -> list[tuple[Optional[str], str]]:
        """In-scope namespace declarations as ordered ``(prefix, uri)`` pairs."""
        ...
    @property
    def comment_text(self) -> Optional[str]:
        """The content of a Comment node, or None for other node kinds."""
        ...
    @property
    def pi_target(self) -> Optional[str]:
        """The target of a ProcessingInstruction node, or None."""
        ...
    @property
    def pi_data(self) -> Optional[str]:
        """The data of a ProcessingInstruction node, or None."""
        ...
    def set_text(self, content: str) -> None:
        """Set XML-compatible content of a Text, CDATA, or Comment node in place."""
        ...
    def set_pi_data(self, data: Optional[str] = None) -> None:
        """Set XML-compatible data of a ProcessingInstruction node."""
        ...
    def set_qname(
        self,
        local_name: str,
        namespace_uri: Optional[str] = None,
        prefix: Optional[str] = None,
    ) -> None:
        """Rename an element node with an XML-compatible namespace URI."""
        ...
    @property
    def line(self) -> int:
        """The line number of this node in the source document."""
        ...
    @property
    def column(self) -> int:
        """The column number of this node in the source document."""
        ...
    @property
    def source_range(self) -> Optional[tuple[int, int]]:
        """The byte range (start, end) of this node in the original source, or None.

        Returns None for programmatically created nodes.
        """
        ...
    @property
    def source(self) -> Optional[str]:
        """The original source text of this node, or None.

        Returns None for programmatically created nodes.
        """
        ...
    def get_attribute(
        self, name: str, namespace_uri: Optional[str] = None
    ) -> Optional[str]:
        """Get an attribute value by local name."""
        ...
    def get_attribute_exact(
        self, name: str, namespace_uri: Optional[str] = None
    ) -> Optional[str]:
        """Get an attribute by exact namespace URI and local name.

        ``namespace_uri=None`` means the no-namespace attribute.
        """
        ...
    def set_attribute(
        self,
        name: str,
        value: str,
        namespace_uri: Optional[str] = None,
        prefix: Optional[str] = None,
    ) -> Optional[str]:
        """Set an attribute with XML-compatible value and namespace URI."""
        ...
    def remove_attribute(
        self, name: str, namespace_uri: Optional[str] = None
    ) -> Optional[str]:
        """Remove an attribute. Returns the old value if any.

        ``namespace_uri=None`` removes the attribute with no namespace and the
        given local name; a namespace URI removes the attribute in exactly that
        namespace. An attribute in a different namespace that shares the local
        name is left untouched.
        """
        ...
    def to_xml(self) -> str:
        """Serialize this node and its subtree to XML."""
        ...
    def to_xml_with_options(
        self,
        indent: Optional[str] = None,
        expand_empty_elements: bool = False,
    ) -> str:
        """Serialize this node and its subtree to XML with formatting options."""
        ...
    def get_elements_by_tag_name(self, name: str) -> list[Node]:
        """Find descendant elements by local tag name."""
        ...
    def get_elements_by_tag_name_ns(self, namespace_uri: str, name: str) -> list[Node]:
        """Find descendant elements by namespace URI and local tag name."""
        ...
    def first_child_element_by_name_ns(
        self, namespace_uri: str, local_name: str
    ) -> Optional[Node]:
        """Find the first direct child element matching the given namespace URI and local name."""
        ...
    def child_elements_by_name_ns(
        self, namespace_uri: str, local_name: str
    ) -> list[Node]:
        """Find all direct child elements matching the given namespace URI and local name."""
        ...
    def matches_name_ns(self, namespace_uri: str, local_name: str) -> bool:
        """Check whether this element matches the given namespace URI and local name.

        Returns False for non-element nodes.
        """
        ...
    def __repr__(self) -> str: ...
    def __str__(self) -> str: ...
    def __len__(self) -> int: ...
    def __iter__(self) -> NodeIterator: ...
    def __getitem__(self, index: int) -> Node: ...
    def __bool__(self) -> bool: ...

class NodeIterator:
    """Iterator over child nodes."""

    def __iter__(self) -> NodeIterator: ...
    def __next__(self) -> Node: ...

class _ElementBase:
    """Native, frozen, freelist-pooled implementation of ``pyuppsala.etree._Element``.

    Owns the ``(_holder, _node, _id)`` state and hot element methods in Rust,
    dispatching cold methods through registered Python helpers. Internal: use
    ``pyuppsala.etree._Element`` rather than referencing this directly.
    """

    def __init__(self, holder: object, node: Node, node_id: int) -> None: ...
    @property
    def _holder(self) -> object: ...
    @_holder.setter
    def _holder(self, value: object) -> None: ...
    @property
    def _node(self) -> Node: ...
    @_node.setter
    def _node(self, value: Node) -> None: ...
    @property
    def _id(self) -> int: ...
    @_id.setter
    def _id(self, value: int) -> None: ...
    def __len__(self) -> int: ...
    @property
    def tag(self) -> object:
        """Clark-notation tag for elements; Comment/PI factory for those nodes."""
    @tag.setter
    def tag(self, value: object) -> None: ...
    @property
    def text(self) -> Optional[str]:
        """Leading text run (or comment/PI body); None if absent."""
    @text.setter
    def text(self, value: Optional[str]) -> None: ...
    @property
    def tail(self) -> Optional[str]:
        """Trailing text run before the next sibling; None if absent."""
    @tail.setter
    def tail(self, value: Optional[str]) -> None: ...
    @property
    def nsmap(self) -> dict[Optional[str], str]:
        """In-scope prefix->URI map (None key = default namespace)."""
    @property
    def prefix(self) -> Optional[str]:
        """The namespace prefix of this element's tag, or None."""
    @property
    def sourceline(self) -> Optional[int]:
        """The 1-based source line of this element."""

def _register_element_helpers(
    comment: object,
    processing_instruction: object,
    set_tag: object,
    set_text: object,
    set_tail: object,
) -> None:
    """Internal: hand the native _ElementBase its etree-layer callables."""
    ...

class Document:
    """An XML document.

    Parse XML with ``Document(xml_string)`` or ``Document.from_bytes(data)``.
    """

    def __init__(
        self,
        xml: str,
        *,
        max_depth: Optional[int] = None,
        max_entity_expansion: Optional[int] = None,
        namespace_aware: Optional[bool] = None,
        forbid_dtd: Optional[bool] = None,
        forbid_entities: Optional[bool] = None,
    ) -> None:
        """Parse an XML string into a Document.

        Optional keyword arguments override uppsala's safe defaults
        (see ``DEFAULT_MAX_DEPTH``, ``DEFAULT_MAX_ENTITY_EXPANSION``).

        Warning:
            Do not source these values from untrusted input - an attacker
            who controls the cap can re-enable the corresponding DoS class.
        """
        ...
    @staticmethod
    def from_bytes(
        data: bytes,
        *,
        max_depth: Optional[int] = None,
        max_entity_expansion: Optional[int] = None,
        namespace_aware: Optional[bool] = None,
        forbid_dtd: Optional[bool] = None,
        forbid_entities: Optional[bool] = None,
    ) -> Document:
        """Parse XML from bytes, with automatic encoding detection (UTF-8/UTF-16).

        Encoding detection is applied in all cases; the keyword arguments do
        not change how the bytes are decoded, so UTF-16 input works with or
        without custom limits.
        """
        ...
    @staticmethod
    def empty() -> Document:
        """Create a new empty document."""
        ...
    @property
    def root(self) -> Node:
        """The root node of the document (the Document node itself)."""
        ...
    @property
    def document_element(self) -> Optional[Node]:
        """The document element (the top-level element), or None."""
        ...
    @property
    def input_text(self) -> str:
        """The original input text that was parsed to create this document.

        Returns an empty string for programmatically constructed documents.
        """
        ...
    def discard_input(self) -> None:
        """Compatibility no-op: the retained input is the document's backing store.

        In the zero-copy model the decoded input cannot be freed while the
        document is alive; ``input_text`` and ``Node.source`` keep working
        after this call.
        """
        ...
    def postprocess_parse_options(
        self,
        remove_comments: bool,
        remove_pis: bool,
        strip_cdata: bool,
    ) -> None:
        """Apply etree XMLParser post-parse transforms natively."""
        ...
    @property
    def doctype(self) -> Optional[str]:
        """The raw ``<!DOCTYPE ...>`` declaration preserved from the source, or None.

        Returns None for documents without a DOCTYPE or for programmatically
        constructed documents. Use ``to_xml_with_options(include_doctype=True)``
        to serialize it back out.
        """
        ...
    def get_elements_by_tag_name(self, name: str) -> list[Node]:
        """Find all elements with the given local tag name."""
        ...
    def get_elements_by_tag_name_ns(self, namespace_uri: str, name: str) -> list[Node]:
        """Find all elements with the given namespace URI and local tag name."""
        ...

    # Tree mutation

    def create_element(
        self,
        local_name: str,
        namespace_uri: Optional[str] = None,
        prefix: Optional[str] = None,
    ) -> Node:
        """Create a new element node with an XML-compatible namespace URI.

        The node is not yet attached to the tree.
        """
        ...
    def create_text(self, text: str) -> Node:
        """Create a new text node from XML-compatible text."""
        ...
    def create_comment(self, text: str) -> Node:
        """Create a new comment node from XML-compatible text."""
        ...
    def create_cdata(self, text: str) -> Node:
        """Create a new CDATA section node from XML-compatible text."""
        ...
    def create_processing_instruction(
        self, target: str, data: Optional[str] = None
    ) -> Node:
        """Create a new processing instruction node with XML-compatible data.

        The node is not yet attached to the tree.
        """
        ...
    def append_child(self, parent: Node, child: Node) -> None:
        """Append a child node to a parent node."""
        ...
    def import_subtree(self, source: Node, inherit_ns: bool = False) -> Node:
        """Deep-copy ``source`` (a node from a different Document) and its whole
        subtree into this document in one native pass, returning the new detached
        node. With ``inherit_ns`` the clone also redeclares the namespace bindings
        ``source`` inherits from ancestors outside the subtree (nearest ancestor
        wins). Raises ValueError if ``source`` belongs to this same Document."""
        ...
    def to_xml_bytes_with_options(
        self,
        indent: Optional[str] = None,
        expand_empty_elements: bool = False,
        include_doctype: bool = False,
    ) -> bytes:
        """Serialize like ``to_xml_with_options`` but return UTF-8 ``bytes``
        (one copy out of the native buffer; used by sibling extensions)."""
        ...
    def _lock_contention_state(self) -> tuple[bool, int]: ...
    def _raw_source_bytes(self) -> Optional[Union[bytes, str]]:
        """Return the original retained UTF-8 ``bytes`` or ``str`` backing this
        document without serializing when unmutated, or ``None`` otherwise.

        Internal hook for sibling extensions (such as pybergshamra).
        """
        ...
    def _inspect_enveloped_signature(
        self, id_attrs: list[str]
    ) -> Optional[tuple[int, int, list[str], list[tuple[str, str]], bool, str]]:
        """Inspect a direct-child ``<ds:Signature>`` on the document element
        without serializing the whole tree.

        Internal hook for sibling extensions (such as pybergshamra).
        """
        ...
    def _stream_c14n(
        self,
        sink_callback: Callable[[bytes], object],
        *,
        exclusive: bool = True,
        with_comments: bool = False,
        include_top_level_misc: bool = False,
        inclusive_prefixes: Optional[list[str]] = None,
        skip_node_index: Optional[int] = None,
        id_attrs: Optional[list[str]] = None,
        initial_ids: Optional[list[str]] = None,
        expected_root_id: Optional[str] = None,
    ) -> tuple[list[tuple[str, str]], bool, bool, Optional[str]]:
        """Stream Canonical XML 1.0 chunks directly from the live document arena
        to ``sink_callback(bytes_chunk)``.

        Internal hook for sibling extensions (such as pybergshamra). Raises
        ``XmlNamespaceError`` on relative namespace URIs and ``ValueError`` on
        documents carrying a DOCTYPE/DTD.
        """
        ...
    def _prepend_fragment_xml(self, xml: str) -> None:
        """Parse a single-element XML fragment and prepend it as the first child
        of the document element without disturbing existing element proxies.

        Internal hook for sibling extensions (such as pybergshamra).
        """
        ...
    def set_namespace_declaration(
        self, node: Node, prefix: Optional[str], uri: str
    ) -> None:
        """Add or replace an ``xmlns`` declaration on an element node.

        ``prefix=None`` sets the default namespace (``xmlns="uri"``).
        ``uri`` must be XML-compatible text.
        """
        ...
    def remove_namespace_declaration(
        self, node: Node, prefix: Optional[str] = None
    ) -> bool:
        """Remove an ``xmlns`` declaration directly from an element node."""
        ...
    def cleanup_namespaces(
        self,
        root: Optional[Node] = None,
        top_nsmap: Optional[Mapping[Optional[str], str]] = None,
        keep_ns_prefixes: Optional[Iterable[Optional[str]]] = None,
    ) -> None:
        """Prune unused and redundant namespace declarations in a subtree."""
        ...
    def insert_before(self, parent: Node, new_child: Node, reference: Node) -> None:
        """Insert a child node before a reference node."""
        ...
    def insert_after(self, parent: Node, new_child: Node, reference: Node) -> None:
        """Insert a child node after a reference node."""
        ...
    def remove_child(self, parent: Node, child: Node) -> None:
        """Remove a child node from its parent."""
        ...
    def replace_child(self, parent: Node, new_child: Node, old_child: Node) -> None:
        """Replace old_child with new_child under the given parent."""
        ...
    def detach(self, node: Node) -> None:
        """Detach a node from its parent, removing it from the tree.

        The node remains valid and can be re-attached elsewhere.
        """
        ...

    # Serialization

    def to_xml(self) -> str:
        """Serialize the document to a compact XML string."""
        ...
    def to_xml_with_options(
        self,
        indent: Optional[str] = None,
        expand_empty_elements: bool = False,
        include_doctype: bool = False,
    ) -> str:
        """Serialize the document to an XML string with formatting options.

        If ``include_doctype`` is True and the document preserved a
        ``<!DOCTYPE ...>`` declaration, it is serialized ahead of the root.
        """
        ...
    def write_to_file(self, path: str) -> None:
        """Write the document to a file."""
        ...

    # XPath

    def prepare_xpath(self) -> None:
        """Prepare the document for XPath evaluation (builds internal indices)."""
        ...
    def __str__(self) -> str: ...
    def __repr__(self) -> str: ...
    def __bool__(self) -> bool: ...

class XPathEvaluator:
    """XPath 1.0 expression evaluator."""

    def __init__(
        self,
        *,
        max_depth: Optional[int] = None,
        max_node_visits: Optional[int] = None,
    ) -> None:
        """Create a new XPath evaluator.

        ``max_depth`` overrides the expression-tree depth cap
        (see ``DEFAULT_MAX_XPATH_DEPTH``). ``max_node_visits`` overrides the
        per-evaluation node-visit budget (see ``DEFAULT_MAX_XPATH_NODE_VISITS``).
        """
        ...
    def add_namespace(self, prefix: str, uri: str) -> None:
        """Register a namespace prefix for use in XPath expressions."""
        ...
    def evaluate(
        self,
        doc: Document,
        expr: str,
        context: Optional[Node] = None,
    ) -> Union[list[Node], bool, float, str]:
        """Evaluate an XPath expression and return the result."""
        ...
    def select(
        self,
        doc: Document,
        expr: str,
        context: Optional[Node] = None,
    ) -> list[Node]:
        """Evaluate an XPath expression and return matching nodes."""
        ...
    def __repr__(self) -> str: ...

class ValidationError:
    """A single XSD validation error with optional location info."""

    message: str
    line: Optional[int]
    column: Optional[int]
    def __repr__(self) -> str: ...
    def __str__(self) -> str: ...

class XsdValidator:
    """XSD 1.1 schema validator."""

    def __init__(
        self,
        schema_xml: str,
        *,
        lenient: bool = False,
        enforce_qname_length_facets: bool = True,
    ) -> None:
        """Create a validator from an XSD schema string."""
        ...
    @staticmethod
    def from_file(
        schema_xml: str,
        base_path: str,
        *,
        lenient: bool = False,
        enforce_qname_length_facets: bool = True,
    ) -> XsdValidator:
        """Create a validator from an XSD schema string with a base path for resolving includes."""
        ...
    def set_enforce_qname_length_facets(self, enforce: bool) -> None:
        """Configure whether QName/NOTATION length facets are enforced."""
        ...
    def set_lenient(self, lenient: bool) -> None:
        """Enable lenient (libxml2-compatible) built-in datatype validation.

        Off by default (strict). When enabled, checks stricter than libxml2 are
        relaxed to match it (notably: ``anyURI`` values containing a space are
        accepted). Use for lxml-compatible validation of real-world documents.
        """
        ...
    def validate(self, doc: Document) -> list[ValidationError]:
        """Validate an XML document. Returns a list of errors (empty = valid)."""
        ...
    def validate_node(self, node: Node) -> list[ValidationError]:
        """Validate one element natively (no serialization), isolating the
        subtree and carrying inherited namespaces. Returns a list of errors
        (empty = valid). Releases the GIL."""
        ...
    def experimental_validate_node(self, node: Node) -> list[ValidationError]:
        """Alias of ``validate_node`` kept from the 0.12 opt-in API."""
        ...
    def validate_str(self, xml: str) -> list[ValidationError]:
        """Validate an XML string. Returns a list of errors (empty = valid)."""
        ...
    def is_valid(self, doc: Document) -> bool:
        """Check if an XML document is valid."""
        ...
    def is_valid_str(self, xml: str) -> bool:
        """Check if an XML string is valid."""
        ...
    def __repr__(self) -> str: ...

class XmlWriter:
    """An imperative XML builder for constructing XML fragments."""

    def __init__(self) -> None: ...
    def write_declaration(self) -> None:
        """Write ``<?xml version="1.0" encoding="UTF-8"?>``."""
        ...
    def write_declaration_full(
        self,
        version: str = "1.0",
        encoding: Optional[str] = None,
        standalone: Optional[bool] = None,
    ) -> None:
        """Write a full XML declaration with custom parameters."""
        ...
    def start_element(
        self, name: str, attrs: Optional[list[tuple[str, str]]] = None
    ) -> None:
        """Start an element with the given name and attributes."""
        ...
    def end_element(self, name: str) -> None:
        """End the current element."""
        ...
    def empty_element(
        self, name: str, attrs: Optional[list[tuple[str, str]]] = None
    ) -> None:
        """Write a self-closing empty element: ``<name/>``."""
        ...
    def empty_element_expanded(
        self, name: str, attrs: Optional[list[tuple[str, str]]] = None
    ) -> None:
        """Write an expanded empty element: ``<name></name>``."""
        ...
    def text(self, content: str) -> None:
        """Write text content (auto-escaped)."""
        ...
    def cdata(self, content: str) -> None:
        """Write a CDATA section."""
        ...
    def comment(self, content: str) -> None:
        """Write a comment."""
        ...
    def processing_instruction(self, target: str, data: Optional[str] = None) -> None:
        """Write a processing instruction."""
        ...
    def raw(self, xml: str) -> None:
        """Write raw XML content (not escaped)."""
        ...
    def to_string(self) -> str:
        """Return the accumulated XML as a string."""
        ...
    def to_bytes(self) -> bytes:
        """Return the accumulated XML as bytes."""
        ...
    def __str__(self) -> str: ...
    def __repr__(self) -> str: ...
    def __len__(self) -> int: ...
    def __bool__(self) -> bool: ...

class XsdRegex:
    """XSD regular expression pattern matcher.

    XSD regexes are implicitly anchored (must match the full string).
    """

    def __init__(self, pattern: str, *, max_depth: Optional[int] = None) -> None:
        """Compile an XSD regex pattern.

        ``max_depth`` overrides the group-nesting cap applied at
        compile time (see ``DEFAULT_MAX_REGEX_GROUP_DEPTH``).
        """
        ...
    def is_match(self, input: str, *, max_steps: Optional[int] = None) -> bool:
        """Test whether the input string fully matches the pattern.

        ``max_steps`` overrides the backtracking-step cap
        (see ``DEFAULT_MAX_REGEX_STEPS``). The matcher returns ``False``
        when the cap is reached, preventing catastrophic-backtracking ReDoS.
        """
        ...
    @property
    def pattern(self) -> str:
        """The original pattern string."""
        ...
    def __repr__(self) -> str: ...
    def __str__(self) -> str: ...

class _XsltStringParam: ...

class Xslt:
    """A compiled XSLT 1.0 stylesheet.

    Compile once and transform many documents to avoid re-parsing and
    re-compiling the stylesheet on every call.
    """

    def __init__(
        self, stylesheet_xml: str, *, exslt: bool = True, max_depth: Optional[int] = None
    ) -> None:
        """Compile an XSLT 1.0 stylesheet from its XML source text.

        ``exslt`` enables the opt-in EXSLT extension-function library
        (``str:``/``math:``/``set:``/``exsl:``); ``date:date-time()`` is always
        available. ``max_depth`` overrides the template-activation recursion cap
        (see ``DEFAULT_MAX_XSLT_DEPTH``).
        """
        ...
    @staticmethod
    def strparam(value: str) -> _XsltStringParam:
        """Wrap literal text for an ordered parameter dictionary."""
        ...
    def transform_document(self, document: Document, *, parameters: Optional[dict[str, Union[str, _XsltStringParam]]] = None, string_parameters: Optional[dict[str, str]] = None) -> str:
        """Apply the stylesheet directly to a parsed ``Document``.

        Never serializes or re-parses the source: the stylesheet runs over the
        document's live DOM. The document is prepared for XPath as a side
        effect (as by ``Document.prepare_xpath()``) but not otherwise mutated.
        """
        ...
    def transform(self, source_xml: str, *, parameters: Optional[dict[str, Union[str, _XsltStringParam]]] = None, string_parameters: Optional[dict[str, str]] = None) -> str:
        """Apply the stylesheet to a source XML string, returning the result."""
        ...

# Module-level functions

def parse(
    xml: str,
    *,
    max_depth: Optional[int] = None,
    max_entity_expansion: Optional[int] = None,
    namespace_aware: Optional[bool] = None,
    forbid_dtd: Optional[bool] = None,
    forbid_entities: Optional[bool] = None,
) -> Document:
    """Parse an XML string and return a Document.

    See ``Document`` for the keyword arguments that override the safe
    parser defaults.
    """
    ...

def parse_bytes(
    data: bytes,
    *,
    max_depth: Optional[int] = None,
    max_entity_expansion: Optional[int] = None,
    namespace_aware: Optional[bool] = None,
    forbid_dtd: Optional[bool] = None,
    forbid_entities: Optional[bool] = None,
) -> Document:
    """Parse XML bytes and return a Document, with automatic encoding detection.

    See ``Document.from_bytes`` for the keyword arguments that override
    the safe parser defaults.
    """
    ...

def parse_many(
    items: list[str | bytes | bytearray],
    *,
    max_threads: Optional[int] = None,
    max_depth: Optional[int] = None,
    max_entity_expansion: Optional[int] = None,
    namespace_aware: Optional[bool] = None,
    forbid_dtd: Optional[bool] = None,
    forbid_entities: Optional[bool] = None,
) -> list[Document | Exception]:
    """Parse many XML documents in parallel across native threads.

    Returns a list index-aligned with ``items``: each slot is either a
    ``Document`` or an exception object (not raised) describing that item\'s
    failure. The whole batch runs with the GIL released.
    """
    ...

# Native fetch APIs (cargo feature "net", on by default). A network-free
# build (``maturin build --no-default-features``) does not have these
# symbols at runtime; gate any use on ``pyuppsala._HAS_NET``. They are
# declared unconditionally here because stubs cannot express build features.

_HAS_NET: bool
"""True when the extension was built with the default-on ``net`` cargo
feature, i.e. ``FetchResult`` / ``fetch_many`` / ``fetch_and_parse_many``
exist at runtime."""

class FetchResult:
    """The result of one URL fetch from ``fetch_many`` / ``fetch_and_parse_many``."""

    url: str
    """The requested URL (as passed in)."""

    status: int
    """HTTP status code (200 for ``file://`` reads)."""

    reason: str
    """Canonical reason phrase for the status, e.g. ``"OK"``."""

    elapsed_ms: float
    """Wall-clock milliseconds spent on this fetch (including retries)."""

    @property
    def headers(self) -> dict[str, str]:
        """Response headers, keys lowercased. Empty for ``file://`` reads."""
        ...

    @property
    def body(self) -> bytes:
        """Raw response body bytes (transparently gunzipped by the client)."""
        ...

    def __repr__(self) -> str: ...

def fetch_many(
    urls: list[str],
    *,
    max_threads: Optional[int] = None,
    timeout: float = 30.0,
    connect_timeout: float = 10.0,
    verify_tls: bool = True,
    follow_redirects: bool = True,
    retries: int = 0,
    retry_backoff: float = 0.5,
    user_agent: Optional[str] = None,
    extra_headers: Optional[dict[str, str]] = None,
    max_body: int = 134_217_728,
) -> list[FetchResult | Exception]:
    """Fetch many URLs concurrently in native threads with the GIL released.

    Returns a list index-aligned with ``urls`` where each slot is either a
    ``FetchResult`` or an exception object (not raised) -- a batch never fails
    wholesale. Non-2xx HTTP responses are returned as results (check
    ``.status``), not errors; ``file://`` URLs read the local filesystem.

    Response bodies are buffered fully in memory, capped at ``max_body``
    bytes (default 128 MiB); a larger body fails that item with a per-item
    error. Pass a larger ``max_body`` to opt in to bigger payloads.
    """
    ...

def fetch_and_parse_many(
    urls: list[str],
    *,
    max_threads: Optional[int] = None,
    timeout: float = 30.0,
    connect_timeout: float = 10.0,
    verify_tls: bool = True,
    follow_redirects: bool = True,
    retries: int = 0,
    retry_backoff: float = 0.5,
    user_agent: Optional[str] = None,
    extra_headers: Optional[dict[str, str]] = None,
    max_body: int = 134_217_728,
    max_depth: Optional[int] = None,
    max_entity_expansion: Optional[int] = None,
    namespace_aware: Optional[bool] = None,
    forbid_dtd: Optional[bool] = None,
    forbid_entities: Optional[bool] = None,
) -> list[tuple[FetchResult, Document] | Exception]:
    """Fetch many URLs and parse each response as XML, all in native threads.

    Each response is parsed on the worker that fetched it, so the body bytes
    never cross the FFI boundary. Returns a list index-aligned with ``urls``:
    each slot is a ``(FetchResult, Document)`` tuple, or an exception object
    for a fetch, non-2xx status, or parse failure of that item. The parser
    keyword arguments match ``parse`` and apply to every item.
    """
    ...

# Default resource-limit constants (uppsala 0.4.0 hardening)

DEFAULT_MAX_DEPTH: int
"""Default maximum element nesting depth (from uppsala's parser::DEFAULT_MAX_DEPTH)."""

DEFAULT_MAX_ENTITY_EXPANSION: int
"""Default maximum total bytes from entity expansion (from uppsala's parser::DEFAULT_MAX_ENTITY_EXPANSION)."""

DEFAULT_MAX_ENTITY_DEPTH: int
"""Default maximum entity-reference nesting depth (from uppsala's parser::DEFAULT_MAX_ENTITY_DEPTH)."""

DEFAULT_MAX_XPATH_DEPTH: int
"""Default maximum XPath expression-tree depth (from uppsala's xpath::DEFAULT_MAX_XPATH_DEPTH)."""

DEFAULT_MAX_XPATH_NODE_VISITS: int
"""Default maximum nodes visited per XPath evaluation (from uppsala's xpath::DEFAULT_MAX_XPATH_NODE_VISITS)."""

DEFAULT_MAX_REGEX_GROUP_DEPTH: int
"""Default maximum XSD regex group-nesting depth (from uppsala's xsd_regex::DEFAULT_MAX_REGEX_GROUP_DEPTH)."""

DEFAULT_MAX_REGEX_STEPS: int
"""Default maximum backtracking steps when matching an XSD regex (from uppsala's xsd_regex::DEFAULT_MAX_REGEX_STEPS)."""

DEFAULT_MAX_XSLT_DEPTH: int
"""Default maximum XSLT template-activation recursion depth (from uppsala's xslt::DEFAULT_MAX_XSLT_DEPTH)."""
