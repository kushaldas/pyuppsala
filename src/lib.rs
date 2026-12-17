mod fast;

use fast::{
    extract_str_backing, is_ascii_ncname, is_ascii_xml_compatible, parse_fast_element_path,
    pystr_as_str, validate_key_borrowed, DetachedDoc, DocLock, DocReadGuard, DocWriteGuard,
    InputBacking, RawBytesInput,
};
use pyo3::create_exception;
use pyo3::exceptions::{PyAttributeError, PyIndexError, PyRuntimeError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyBytes, PyDict, PyList, PySlice, PyString, PyTuple};

use std::borrow::Cow;
use std::cell::{Cell, RefCell, UnsafeCell};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use uppsala::dom::{
    Attribute as UAttribute, NodeId, NodeKind, NodeKindTag, QName as UQName, XmlWriteOptions,
    COMPACT_NS_NONE,
};
use uppsala::parser::Parser as UParser;
use uppsala::parser::{DEFAULT_MAX_DEPTH, DEFAULT_MAX_ENTITY_DEPTH, DEFAULT_MAX_ENTITY_EXPANSION};
use uppsala::pull::{PullEvent as UPullEvent, PullParser as UPullParser};
use uppsala::writer::XmlWriter as UXmlWriter;
use uppsala::xpath::{XPathEvaluator as UXPathEvaluator, XPathValue as UXPathValue};
use uppsala::xsd::{XsdOptions as UXsdOptions, XsdValidator as UXsdValidator};
use uppsala::{Document as UDocument, XmlError, XmlResult};

type NativeDoc<'a> = UDocument<'a>;

self_cell::self_cell!(
    /// Self-referential zero-copy storage for a document borrowing its input.
    struct DocCell {
        owner: InputBacking,
        #[covariant]
        dependent: NativeDoc,
    }
);

/// An Uppsala document that owns the input backing its borrowed DOM strings.
/// Wraps `DocCell` in `Arc` for O(1) Copy-on-Write standalone `deepcopy`.
struct OwnedDoc {
    cell: Arc<DocCell>,
    mut_gen: u64,
}

impl OwnedDoc {
    fn try_parse_backing<E>(
        input: InputBacking,
        parse: impl for<'a> FnOnce(&'a str) -> Result<NativeDoc<'a>, E>,
    ) -> Result<Self, (E, InputBacking)> {
        match DocCell::try_new_or_recover(input, |owner| parse(owner.as_str())) {
            Ok(cell) => Ok(Self {
                cell: Arc::new(cell),
                mut_gen: 0,
            }),
            Err((owner, error)) => Err((error, owner)),
        }
    }

    fn try_parse<E>(
        input: String,
        parse: impl for<'a> FnOnce(&'a str) -> Result<NativeDoc<'a>, E>,
    ) -> Result<Self, (E, InputBacking)> {
        Self::try_parse_backing(InputBacking::Owned(input), parse)
    }

    fn from_owned(doc: NativeDoc<'static>) -> Self {
        Self {
            cell: Arc::new(DocCell::new(InputBacking::Owned(String::new()), |_owner| {
                doc
            })),
            mut_gen: 0,
        }
    }

    #[inline(always)]
    fn input(&self) -> &str {
        self.cell.borrow_owner().as_str()
    }

    #[inline(always)]
    fn doc(&self) -> &NativeDoc<'_> {
        self.cell.borrow_dependent()
    }

    #[inline(always)]
    fn ensure_unique(&mut self) -> &mut DocCell {
        if Arc::strong_count(&self.cell) > 1 {
            self.materialize_cow();
        }
        Arc::get_mut(&mut self.cell).expect("OwnedDoc unique after COW")
    }

    #[cold]
    #[inline(never)]
    fn materialize_cow(&mut self) {
        let cloned = self.cell.borrow_dependent().clone_as_static();
        self.cell = Arc::new(DocCell::new(InputBacking::Owned(String::new()), |_| cloned));
    }

    #[inline(always)]
    fn with_doc_mut<R>(&mut self, f: impl for<'a> FnOnce(&'a str, &mut NativeDoc<'a>) -> R) -> R {
        self.mut_gen = self.mut_gen.wrapping_add(1);
        self.ensure_unique()
            .with_dependent_mut(|owner, doc| f(owner.as_str(), doc))
    }

    #[inline(always)]
    fn prepare_xpath(&mut self) {
        self.ensure_unique()
            .with_dependent_mut(|_owner, doc| doc.prepare_xpath());
    }
}

type SharedDoc = Arc<DocLock<OwnedDoc>>;

/// Lock two distinct documents in global `Arc` address order (read + write) under GIL.
/// Lock two distinct documents in global `Arc` address order (`src` read + `dst` write) under GIL.
#[inline]
fn lock_src_read_dst_write_gil<'a>(
    py: Python<'a>,
    src: &'a SharedDoc,
    dst: &'a SharedDoc,
) -> PyResult<(DocReadGuard<'a, OwnedDoc>, DocWriteGuard<'a, OwnedDoc>)> {
    DocLock::lock_read_write_gil(py, src, dst)
}

#[inline]
fn lock_err_to_pyerr(msg: &'static str) -> PyErr {
    PyRuntimeError::new_err(msg)
}

/// Lock two distinct documents in global `Arc` address order (read + read) under GIL.
#[inline]
fn lock_two_read_gil<'a>(
    py: Python<'a>,
    a: &'a SharedDoc,
    b: &'a SharedDoc,
) -> PyResult<(DocReadGuard<'a, OwnedDoc>, DocReadGuard<'a, OwnedDoc>)> {
    DocLock::lock_two_read_gil(py, a, b)
}

// ---------------------------------------------------------------------------
// Custom Python exceptions
// ---------------------------------------------------------------------------

// The module name passed to `create_exception!` becomes each exception's
// Python `__module__`. Use the public package `pyuppsala` (which re-exports
// these exceptions) rather than the internal `_pyuppsala` extension: there is
// no importable top-level `_pyuppsala` module, so the latter breaks pickling
// and produces misleading tracebacks. With `pyuppsala`, `__module__` resolves
// via the package's re-exports.
create_exception!(pyuppsala, XmlParseError, pyo3::exceptions::PyException);
create_exception!(
    pyuppsala,
    XmlWellFormednessError,
    pyo3::exceptions::PyException
);
create_exception!(pyuppsala, XmlNamespaceError, pyo3::exceptions::PyException);
create_exception!(pyuppsala, XPathError, pyo3::exceptions::PyException);
create_exception!(pyuppsala, XsdValidationError, pyo3::exceptions::PyException);

fn xml_error_to_pyerr(e: XmlError) -> PyErr {
    match e {
        XmlError::Parse(ref pe) => {
            XmlParseError::new_err(format!("{}:{}: {}", pe.line, pe.column, pe.message))
        }
        XmlError::WellFormedness(ref we) => {
            XmlWellFormednessError::new_err(format!("{}:{}: {}", we.line, we.column, we.message))
        }
        XmlError::Namespace(ref ne) => {
            XmlNamespaceError::new_err(format!("{}:{}: {}", ne.line, ne.column, ne.message))
        }
        XmlError::XPath(ref xe) => XPathError::new_err(xe.message.clone()),
        XmlError::Validation(ref ve) => {
            let loc = match (ve.line, ve.column) {
                (Some(l), Some(c)) => format!("{}:{}: ", l, c),
                (Some(l), None) => format!("{}: ", l),
                _ => String::new(),
            };
            XsdValidationError::new_err(format!("{}{}", loc, ve.message))
        }
        XmlError::UnexpectedEof => XmlParseError::new_err("Unexpected end of input".to_string()),
    }
}

fn is_xml_name_start(c: char) -> bool {
    // The exact XML 1.0 NameStartChar production. The ranges are kept literal
    // (rather than a single 0xC0..=0xD7FF span) so disallowed code points such
    // as U+00D7, U+00F7, and the combining marks at U+0300..U+036F are excluded.
    let u = c as u32;
    c == ':'
        || c == '_'
        || c.is_ascii_alphabetic()
        || (0x00C0..=0x00D6).contains(&u)
        || (0x00D8..=0x00F6).contains(&u)
        || (0x00F8..=0x02FF).contains(&u)
        || (0x0370..=0x037D).contains(&u)
        || (0x037F..=0x1FFF).contains(&u)
        || (0x200C..=0x200D).contains(&u)
        || (0x2070..=0x218F).contains(&u)
        || (0x2C00..=0x2FEF).contains(&u)
        || (0x3001..=0xD7FF).contains(&u)
        || (0xF900..=0xFDCF).contains(&u)
        || (0xFDF0..=0xFFFD).contains(&u)
        || (0x10000..=0xEFFFF).contains(&u)
}

fn is_xml_name_char(c: char) -> bool {
    let u = c as u32;
    is_xml_name_start(c)
        || c == '-'
        || c == '.'
        || c.is_ascii_digit()
        || c == '\u{00B7}'
        || (0x0300..=0x036F).contains(&u)
        || (0x203F..=0x2040).contains(&u)
}

fn validate_name_with<F, G>(value: &str, what: &str, start_ok: F, char_ok: G) -> PyResult<()>
where
    F: Fn(char) -> bool,
    G: Fn(char) -> bool,
{
    let mut chars = value.chars();
    match chars.next() {
        Some(first) if start_ok(first) && chars.all(char_ok) => Ok(()),
        _ => Err(PyValueError::new_err(format!(
            "Invalid {} name: {:?}",
            what, value
        ))),
    }
}

fn validate_xml_name(value: &str, what: &str) -> PyResult<()> {
    // The streaming writer accepts already-prefixed names like "x:item", so it
    // validates XML Name rather than NCName.
    validate_name_with(value, what, is_xml_name_start, is_xml_name_char)
}

fn validate_ncname(value: &str, what: &str) -> PyResult<()> {
    // DOM builders receive local names and prefixes separately.  A colon inside
    // either one would be ambiguous and can produce malformed serialized XML.
    validate_name_with(
        value,
        what,
        |c| c != ':' && is_xml_name_start(c),
        |c| c != ':' && is_xml_name_char(c),
    )
}

/// Validate string content that will be stored in XML text, attributes, or URI
/// slots before serialization.
///
/// Python ``str`` values can carry code points that XML 1.0 cannot represent.
/// Rejecting them at the binding boundary keeps the DOM and its own serialized
/// output consistent with lxml-style API behavior. Rust ``char`` values are
/// already Unicode scalar values, so surrogate code points are impossible here.
fn check_xml_string_compatible(value: &str) -> PyResult<()> {
    if value.chars().any(|c| {
        matches!(
            c as u32,
            0x00..=0x08 | 0x0B | 0x0C | 0x0E..=0x1F | 0xFFFE | 0xFFFF
        )
    }) {
        Err(PyValueError::new_err(
            "All strings must be XML compatible: Unicode or ASCII, no NULL bytes or control characters",
        ))
    } else {
        Ok(())
    }
}

/// Return the Python ``repr(obj)`` text for error messages.
fn py_repr_string(obj: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(obj.repr()?.to_string_lossy().into_owned())
}

/// Split an etree key in Clark notation into ``(namespace_uri, local_name)``.
///
/// This helper is shared by tag-like values and attribute keys. ``{}local`` is
/// normalized to the no-namespace case to match lxml behavior.
fn split_etree_key_str(value: &str) -> PyResult<(Option<String>, String)> {
    if let Some(rest) = value.strip_prefix('{') {
        let Some((uri, local)) = rest.split_once('}') else {
            return Err(PyValueError::new_err(format!(
                "Invalid etree key {:?}",
                value
            )));
        };
        check_xml_string_compatible(uri)?;
        validate_ncname(local, "etree key")?;
        Ok((
            if uri.is_empty() {
                None
            } else {
                Some(uri.to_string())
            },
            local.to_string(),
        ))
    } else {
        validate_ncname(value, "etree key")?;
        Ok((None, value.to_string()))
    }
}

/// Parse a Python etree key from a string or QName-like object.
///
/// Missing ``.text`` (or an ``AttributeError`` during lookup) is treated as "not QName-like".
/// Non-``AttributeError`` lookup failures are propagated so user code is not hidden behind a generic type error.
fn split_etree_key_py(key: &Bound<'_, PyAny>) -> PyResult<(Option<String>, String)> {
    if let Ok(value) = key.extract::<&str>() {
        return split_etree_key_str(value);
    }
    match key.getattr("text") {
        Ok(text) => {
            if let Ok(value) = text.extract::<&str>() {
                return split_etree_key_str(value);
            }
        }
        Err(err) if err.is_instance_of::<PyAttributeError>(key.py()) => {}
        Err(err) => return Err(err),
    }
    let key_repr = py_repr_string(key)?;
    Err(pyo3::exceptions::PyTypeError::new_err(format!(
        "Invalid etree key {}",
        key_repr
    )))
}

fn validate_prefix(prefix: Option<&str>) -> PyResult<Option<&str>> {
    match prefix {
        Some("") | None => Ok(None),
        Some(p) => {
            validate_ncname(p, "namespace prefix")?;
            Ok(Some(p))
        }
    }
}

// The two namespaces the XML Namespaces spec reserves and binds to fixed
// prefixes. They guard against rebinding `xml`/`xmlns` or declaring them in
// ways that would produce invalid XML.
const XML_NAMESPACE: &str = "http://www.w3.org/XML/1998/namespace";
const XMLNS_NAMESPACE: &str = "http://www.w3.org/2000/xmlns/";

/// Validate a `(namespace_uri, prefix)` pair used to build an element or
/// attribute QName.
///
/// Returns the normalized prefix (empty string mapped to `None`). A prefix is
/// only meaningful alongside a namespace URI, so a prefix supplied without a
/// namespace is rejected rather than being silently dropped. The namespace URI
/// must be XML-compatible text when present. The XML Namespaces reserved
/// bindings are enforced too, so a QName cannot use the `xmlns` prefix, rebind
/// the `xml` prefix or XML namespace, or sit in the `xmlns` namespace - all of
/// which would serialize to invalid XML.
fn validate_qname_parts<'a>(
    namespace_uri: Option<&str>,
    prefix: Option<&'a str>,
) -> PyResult<Option<&'a str>> {
    let prefix = validate_prefix(prefix)?;
    match namespace_uri {
        None => {
            if prefix.is_some() {
                return Err(PyValueError::new_err(
                    "a namespace prefix requires a namespace URI",
                ));
            }
        }
        Some(ns) => {
            check_xml_string_compatible(ns)?;
            if prefix == Some("xmlns") {
                return Err(PyValueError::new_err(
                    "the \"xmlns\" prefix is reserved and cannot be used as a name prefix",
                ));
            }
            if ns == XMLNS_NAMESPACE {
                return Err(PyValueError::new_err(
                    "the xmlns namespace cannot be used for element or attribute names",
                ));
            }
            if prefix == Some("xml") && ns != XML_NAMESPACE {
                return Err(PyValueError::new_err(
                    "the \"xml\" prefix can only be bound to the XML namespace",
                ));
            }
            if ns == XML_NAMESPACE && prefix != Some("xml") {
                return Err(PyValueError::new_err(
                    "the XML namespace can only be used with the \"xml\" prefix",
                ));
            }
        }
    }
    Ok(prefix)
}

/// Reject non-XML-compatible namespace declaration URIs and `xmlns`
/// declarations that the XML Namespaces spec forbids: the reserved `xmlns`
/// prefix, rebinding the `xml` prefix or XML namespace to anything else, and
/// declaring the `xmlns` namespace at all. These would otherwise serialize to
/// invalid XML or clobber the standard `xml` binding.
fn validate_ns_declaration(prefix: Option<&str>, uri: &str) -> PyResult<()> {
    check_xml_string_compatible(uri)?;
    if prefix == Some("xmlns") {
        return Err(PyValueError::new_err(
            "the \"xmlns\" prefix is reserved and cannot be declared",
        ));
    }
    if prefix == Some("xml") && uri != XML_NAMESPACE {
        return Err(PyValueError::new_err(
            "the \"xml\" prefix can only be bound to the XML namespace",
        ));
    }
    if uri == XML_NAMESPACE && prefix != Some("xml") {
        return Err(PyValueError::new_err(
            "the XML namespace can only be bound to the \"xml\" prefix",
        ));
    }
    if uri == XMLNS_NAMESPACE {
        return Err(PyValueError::new_err(
            "the xmlns namespace cannot be declared",
        ));
    }
    Ok(())
}

fn validate_pi_target(target: &str) -> PyResult<()> {
    validate_xml_name(target, "processing instruction target")?;
    if target.eq_ignore_ascii_case("xml") {
        return Err(PyValueError::new_err(
            "Invalid processing instruction target: reserved XML target",
        ));
    }
    Ok(())
}

fn writer_attr_refs(attrs: &Option<Vec<(String, String)>>) -> PyResult<Vec<(&str, &str)>> {
    // Attribute values are escaped by the writer. Attribute names are not, so
    // validate them before handing references to the underlying writer.
    match attrs {
        Some(a) => {
            for (name, _) in a {
                validate_xml_name(name, "attribute")?;
            }
            Ok(a.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect())
        }
        None => Ok(Vec::new()),
    }
}

// ---------------------------------------------------------------------------
// Shared document handle - allows multiple Python objects to reference one DOM
// ---------------------------------------------------------------------------

/// Find bare element names whose lexical default namespace changes validation.
/// Attributes are deliberately excluded: default namespaces never qualify them.
fn validation_default_names(doc: &UDocument<'_>, root: NodeId) -> Vec<(NodeId, String)> {
    let mut changes = Vec::new();
    let mut stack = vec![(root, None::<String>)];
    while let Some((id, mut default_ns)) = stack.pop() {
        let Some(element) = doc.element(id) else {
            continue;
        };
        for (prefix, uri) in &element.namespace_declarations {
            if prefix.is_empty() {
                default_ns = if uri.is_empty() {
                    None
                } else {
                    Some(uri.to_string())
                };
            }
        }
        if element.name.prefix.is_none() && element.name.namespace_uri.is_none() {
            if let Some(uri) = &default_ns {
                changes.push((id, uri.clone()));
            }
        }
        stack.extend(
            doc.children(id)
                .into_iter()
                .map(|child| (child, default_ns.clone())),
        );
    }
    changes
}

fn release_detached_subtree_payload(doc: &mut UDocument<'_>, root: NodeId) {
    let children = doc.children(root);
    for child in children {
        release_detached_subtree_payload(doc, child);
    }
    if let Some(kind) = doc.node_kind_mut(root) {
        match kind {
            NodeKind::Element(el) => {
                el.attributes.clear();
                el.namespace_declarations.clear();
            }
            NodeKind::Text(text) | NodeKind::CData(text) | NodeKind::Comment(text) => {
                *text = Cow::Borrowed("");
            }
            NodeKind::ProcessingInstruction(pi) => {
                pi.data = None;
            }
            NodeKind::Document | NodeKind::Attribute(_, _) => {}
        }
    }
}

fn clear_following_tail(doc: &mut UDocument<'_>, node: NodeId) {
    let mut sibling = doc.next_sibling(node);
    while let Some(id) = sibling {
        let is_tail = matches!(
            doc.node_kind(id),
            Some(NodeKind::Text(_)) | Some(NodeKind::CData(_))
        );
        if !is_tail {
            break;
        }
        sibling = doc.next_sibling(id);
        doc.detach(id);
    }
}

fn clear_element_contents(doc: &mut UDocument<'_>, node: NodeId, keep_tail: bool) {
    let children = doc.children(node);
    for child in children {
        doc.detach(child);
    }
    if let Some(kind) = doc.node_kind_mut(node) {
        match kind {
            NodeKind::Element(el) => {
                el.attributes.clear();
            }
            NodeKind::Comment(text) | NodeKind::Text(text) | NodeKind::CData(text) => {
                *text = Cow::Borrowed("");
            }
            NodeKind::ProcessingInstruction(pi) => {
                pi.data = None;
            }
            NodeKind::Document | NodeKind::Attribute(_, _) => {}
        }
    }
    if !keep_tail {
        clear_following_tail(doc, node);
    }
}

/// Ensure a Python ``Node`` handle belongs to the receiver ``Document``.
///
/// Uppsala ``NodeId`` values are scoped to one document, but the Python binding
/// exposes nodes as independent handles. Same-document mutators must reject a
/// handle from another document before passing its numeric id into the receiver
/// document, otherwise a colliding id could select and mutate the wrong node.
fn ensure_node_in_document(doc: &SharedDoc, node: &Node, role: &str) -> PyResult<()> {
    if Arc::ptr_eq(doc, &node.doc) {
        Ok(())
    } else {
        Err(PyValueError::new_err(format!(
            "{} belongs to a different Document",
            role
        )))
    }
}

// ---------------------------------------------------------------------------
// QName - Python wrapper
// ---------------------------------------------------------------------------

/// A qualified XML name with optional namespace URI and prefix.
#[pyclass(name = "QName", from_py_object)]
#[derive(Clone)]
struct QName {
    namespace_uri: Option<String>,
    prefix: Option<String>,
    local_name: String,
}

#[pymethods]
impl QName {
    #[new]
    #[pyo3(signature = (local_name, namespace_uri=None, prefix=None))]
    fn new(
        local_name: String,
        namespace_uri: Option<String>,
        prefix: Option<String>,
    ) -> PyResult<Self> {
        validate_ncname(&local_name, "local")?;
        // Enforce the same QName invariants as the DOM builders (a prefix
        // requires a namespace URI, plus the reserved xml/xmlns bindings) and
        // normalize an empty prefix to None, so a QName can never represent a
        // name that create_element/set_attribute/set_qname would reject.
        let prefix =
            validate_qname_parts(namespace_uri.as_deref(), prefix.as_deref())?.map(str::to_string);
        Ok(QName {
            namespace_uri,
            prefix,
            local_name,
        })
    }

    /// The local part of the name.
    #[getter]
    fn local_name(&self) -> &str {
        &self.local_name
    }

    /// The namespace URI, or None.
    #[getter]
    fn namespace_uri(&self) -> Option<&str> {
        self.namespace_uri.as_deref()
    }

    /// The namespace prefix, or None.
    #[getter]
    fn prefix(&self) -> Option<&str> {
        self.prefix.as_deref()
    }

    /// The prefixed name (e.g. "soap:Envelope" or just "root").
    #[getter]
    fn prefixed_name(&self) -> String {
        match &self.prefix {
            Some(p) => format!("{}:{}", p, self.local_name),
            None => self.local_name.clone(),
        }
    }

    /// Check whether this QName matches the given local name and optional namespace URI.
    #[pyo3(signature = (local_name, namespace_uri=None))]
    fn matches(&self, local_name: &str, namespace_uri: Option<&str>) -> bool {
        self.local_name == local_name && self.namespace_uri.as_deref() == namespace_uri
    }

    fn __repr__(&self) -> String {
        match (&self.namespace_uri, &self.prefix) {
            (Some(ns), Some(p)) => {
                format!(
                    "QName('{}', namespace_uri='{}', prefix='{}')",
                    self.local_name, ns, p
                )
            }
            (Some(ns), None) => {
                format!("QName('{}', namespace_uri='{}')", self.local_name, ns)
            }
            _ => format!("QName('{}')", self.local_name),
        }
    }

    fn __str__(&self) -> String {
        self.prefixed_name()
    }

    fn __eq__(&self, other: &QName) -> bool {
        self.local_name == other.local_name && self.namespace_uri == other.namespace_uri
    }

    fn __hash__(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.local_name.hash(&mut hasher);
        self.namespace_uri.hash(&mut hasher);
        hasher.finish()
    }
}

impl QName {
    fn from_uqname(q: &UQName<'_>) -> Self {
        QName {
            namespace_uri: q.namespace_uri.as_ref().map(|s| s.to_string()),
            prefix: q.prefix.as_ref().map(|s| s.to_string()),
            local_name: q.local_name.to_string(),
        }
    }
}

// ---------------------------------------------------------------------------
// Attribute - Python wrapper
// ---------------------------------------------------------------------------

/// An XML attribute with a qualified name and string value.
#[pyclass(name = "Attribute", from_py_object)]
#[derive(Clone)]
struct Attribute {
    name: QName,
    value: String,
}

#[pymethods]
impl Attribute {
    /// The qualified name of this attribute.
    #[getter]
    fn name(&self) -> QName {
        self.name.clone()
    }

    /// The attribute value.
    #[getter]
    fn value(&self) -> &str {
        &self.value
    }

    fn __repr__(&self) -> String {
        format!("Attribute({}='{}')", self.name.__str__(), self.value)
    }

    fn __str__(&self) -> String {
        format!("{}=\"{}\"", self.name.__str__(), self.value)
    }
}

impl Attribute {
    fn from_uattr(a: &UAttribute<'_>) -> Self {
        Attribute {
            name: QName::from_uqname(&a.name),
            value: a.value.to_string(),
        }
    }
}

// ---------------------------------------------------------------------------
// Node - a lightweight handle into a Document
// ---------------------------------------------------------------------------

/// A node within an XML document.
///
/// Nodes are lightweight handles - the actual data lives inside the Document.
/// Do not use a Node after its parent Document has been garbage collected.
// freelist: Node shells are the churn object of the binding (every
// navigation step creates a short-lived (Arc, NodeId) pair); pooling frees
// them without malloc/free round-trips. Node is final (not subclassable), so
// the freelist always applies. Bench-gated -- see benchmarks/etree_bench.py.
#[pyclass(name = "Node", from_py_object, freelist = 2048)]
#[derive(Clone)]
struct Node {
    doc: SharedDoc,
    id: NodeId,
}

#[pymethods]
impl Node {
    /// The kind of this node as a string: "document", "element", "text",
    /// "comment", "processing_instruction", "cdata", or "attribute".
    #[getter]
    fn kind(&self, py: Python<'_>) -> PyResult<&'static str> {
        let guard = self.doc.read_gil(py)?;
        match guard.doc().node_kind_tag_of(self.id) {
            Some(NodeKindTag::Document) => Ok("document"),
            Some(NodeKindTag::Element) => Ok("element"),
            Some(NodeKindTag::Text) => Ok("text"),
            Some(NodeKindTag::Comment) => Ok("comment"),
            Some(NodeKindTag::ProcessingInstruction) => Ok("processing_instruction"),
            Some(NodeKindTag::CData) => Ok("cdata"),
            Some(NodeKindTag::Attribute) => Ok("attribute"),
            None => Err(PyValueError::new_err("Invalid node")),
        }
    }

    /// The tag name (QName) for element nodes, or None for other node kinds.
    #[getter]
    fn tag(&self, py: Python<'_>) -> PyResult<Option<QName>> {
        let guard = self.doc.read_gil(py)?;
        Ok(guard
            .doc()
            .element_qname_parts(self.id)
            .map(|(ns, pfx, local)| QName {
                namespace_uri: ns.map(str::to_string),
                prefix: pfx.map(str::to_string),
                local_name: local.to_string(),
            }))
    }

    /// The element's tag in Clark `{uri}local` notation, built natively, or
    /// None for non-element nodes.
    fn clark_tag(&self, py: Python<'_>) -> PyResult<Option<String>> {
        let guard = self.doc.read_gil(py)?;
        Ok(guard
            .doc()
            .element_qname_parts(self.id)
            .map(|(ns, _, local)| match ns {
                Some(ns) if !ns.is_empty() => format!("{{{}}}{}", ns, local),
                _ => local.to_string(),
            }))
    }

    /// The text content for text/comment/cdata nodes, or None.
    #[getter]
    fn text(&self, py: Python<'_>) -> PyResult<Option<String>> {
        let guard = self.doc.read_gil(py)?;
        Ok(guard.doc().text_content(self.id).map(|s| s.to_string()))
    }

    /// Recursively collected text content of this node and all descendants.
    #[getter]
    fn text_content(&self, py: Python<'_>) -> PyResult<String> {
        let guard = self.doc.read_gil(py)?;
        Ok(guard.doc().text_content_deep(self.id))
    }

    /// For attribute nodes (e.g. from an XPath ``@name`` / attribute-axis
    /// selection), the attribute's string value; ``None`` for every other node
    /// kind.
    #[getter]
    fn attribute_value(&self, py: Python<'_>) -> PyResult<Option<String>> {
        let guard = self.doc.read_gil(py)?;
        Ok(guard.doc().attribute_value(self.id).map(str::to_string))
    }

    /// The text of the first Text or CDATA child, or None.
    #[getter]
    fn element_text(&self, py: Python<'_>) -> PyResult<Option<String>> {
        let guard = self.doc.read_gil(py)?;
        Ok(guard.doc().element_text(self.id).map(|s| s.to_string()))
    }

    /// The list of attributes for element nodes.
    #[getter]
    fn attributes(&self, py: Python<'_>) -> PyResult<Vec<Attribute>> {
        let guard = self.doc.read_gil(py)?;
        match guard.doc().element(self.id) {
            Some(el) => Ok(el.attributes.iter().map(Attribute::from_uattr).collect()),
            None => Ok(Vec::new()),
        }
    }

    /// Get an attribute value by local name.
    #[pyo3(signature = (name, namespace_uri=None))]
    fn get_attribute(
        &self,
        py: Python<'_>,
        name: &str,
        namespace_uri: Option<&str>,
    ) -> PyResult<Option<String>> {
        let guard = self.doc.read_gil(py)?;
        match namespace_uri {
            Some(ns) => Ok(guard
                .doc()
                .get_attribute_ns(self.id, ns, name)
                .map(|s| s.to_string())),
            None => Ok(guard
                .doc()
                .get_attribute(self.id, name)
                .map(|s| s.to_string())),
        }
    }

    /// Get an attribute value by exact namespace URI and local name.
    #[pyo3(signature = (name, namespace_uri=None))]
    fn get_attribute_exact(
        &self,
        py: Python<'_>,
        name: &str,
        namespace_uri: Option<&str>,
    ) -> PyResult<Option<String>> {
        let guard = self.doc.read_gil(py)?;
        Ok(guard
            .doc()
            .get_attribute_exact(self.id, namespace_uri, name)
            .map(str::to_string))
    }

    /// Set an attribute with XML-compatible value and namespace URI.
    #[pyo3(signature = (name, value, namespace_uri=None, prefix=None))]
    fn set_attribute(
        &self,
        py: Python<'_>,
        name: &str,
        value: &str,
        namespace_uri: Option<&str>,
        prefix: Option<&str>,
    ) -> PyResult<Option<String>> {
        let mut guard = self.doc.write_gil(py)?;
        guard.with_doc_mut(|_input, doc| {
            if doc.node_kind_tag_of(self.id) != Some(NodeKindTag::Element) {
                return Err(PyValueError::new_err("Node is not an element"));
            }
            validate_ncname(name, "attribute")?;
            check_xml_string_compatible(value)?;
            let prefix = validate_qname_parts(namespace_uri, prefix)?;
            if let Ok(old) = doc.set_attribute_compact(self.id, name, namespace_uri, prefix, value)
            {
                return Ok(old);
            }
            match doc.element_mut(self.id) {
                Some(el) => {
                    let qname = match (namespace_uri, prefix) {
                        (Some(ns), Some(p)) => {
                            UQName::full(p.to_string(), ns.to_string(), name.to_string())
                        }
                        (Some(ns), None) => {
                            UQName::with_namespace(ns.to_string(), name.to_string())
                        }
                        _ => UQName::local(name.to_string()),
                    };
                    let old = el.set_attribute(qname, std::borrow::Cow::Owned(value.to_string()));
                    Ok(old.map(|s| s.to_string()))
                }
                None => Err(PyValueError::new_err("Node is not an element")),
            }
        })
    }

    /// Remove an attribute. Returns the old value if any.
    #[pyo3(signature = (name, namespace_uri=None))]
    fn remove_attribute(
        &self,
        py: Python<'_>,
        name: &str,
        namespace_uri: Option<&str>,
    ) -> PyResult<Option<String>> {
        let mut guard = self.doc.write_gil(py)?;
        guard.with_doc_mut(|_input, doc| {
            if let Ok(old) = doc.remove_attribute_compact(self.id, name, namespace_uri) {
                return Ok(old);
            }
            match doc.element_mut(self.id) {
                Some(el) => {
                    let pos = el.attributes.iter().position(|a| {
                        a.name.local_name.as_ref() == name
                            && a.name.namespace_uri.as_deref() == namespace_uri
                    });
                    Ok(pos.map(|i| el.attributes.remove(i).value.into_owned()))
                }
                None => Err(PyValueError::new_err("Node is not an element")),
            }
        })
    }

    /// The parent node, or None for the root.
    #[getter]
    fn parent(&self, py: Python<'_>) -> PyResult<Option<Node>> {
        let guard = self.doc.read_gil(py)?;
        Ok(guard.doc().parent(self.id).map(|pid| Node {
            doc: Arc::clone(&self.doc),
            id: pid,
        }))
    }

    /// The child nodes of this node.
    #[getter]
    fn children(&self, py: Python<'_>) -> PyResult<Vec<Node>> {
        let guard = self.doc.read_gil(py)?;
        Ok(guard
            .doc()
            .children(self.id)
            .into_iter()
            .map(|cid| Node {
                doc: Arc::clone(&self.doc),
                id: cid,
            })
            .collect())
    }

    /// The children lxml treats as element content: elements, comments and
    /// processing instructions, in document order.
    fn content_children(&self, py: Python<'_>) -> PyResult<Vec<Node>> {
        let guard = self.doc.read_gil(py)?;
        let mut ids = Vec::new();
        guard.doc().content_children_ids(self.id, &mut ids);
        Ok(ids
            .into_iter()
            .map(|cid| Node {
                doc: Arc::clone(&self.doc),
                id: cid,
            })
            .collect())
    }

    /// The number of content children (elements, comments and processing
    /// instructions), counted natively without materialising any `Node`.
    fn content_child_count(&self, py: Python<'_>) -> PyResult<usize> {
        let guard = self.doc.read_gil(py)?;
        Ok(guard.doc().content_child_count(self.id))
    }

    /// The element's leading text/CDATA run as a single string (etree `.text`).
    fn leading_text_run(&self, py: Python<'_>) -> PyResult<Option<String>> {
        let guard = self.doc.read_gil(py)?;
        Ok(leading_text_run_detached(guard.doc(), self.id))
    }

    /// The element's trailing text/CDATA run as a single string (etree `.tail`).
    fn tail_text_run(&self, py: Python<'_>) -> PyResult<Option<String>> {
        let guard = self.doc.read_gil(py)?;
        let doc = guard.doc();
        let mut out: Option<String> = None;
        let mut sib = doc.next_sibling(self.id);
        while let Some(sid) = sib {
            match doc.text_content(sid) {
                Some(s) => {
                    out.get_or_insert_with(String::new).push_str(s);
                    sib = doc.next_sibling(sid);
                }
                None => break,
            }
        }
        Ok(out)
    }

    /// A stable integer identity for this node within its Document.
    #[getter]
    fn node_id(&self) -> usize {
        self.id.index()
    }

    /// Return a lazy pre-order descendant iterator over this node and its subtree.
    fn iter_descendants(&self, tag: Option<&str>) -> DescendantIterator {
        DescendantIterator {
            doc: Arc::clone(&self.doc),
            stack: vec![self.id],
            filter: DescFilter::parse(tag),
        }
    }

    /// The first child node, or None.
    #[getter]
    fn first_child(&self, py: Python<'_>) -> PyResult<Option<Node>> {
        let guard = self.doc.read_gil(py)?;
        Ok(guard.doc().first_child(self.id).map(|cid| Node {
            doc: Arc::clone(&self.doc),
            id: cid,
        }))
    }

    /// The last child node, or None.
    #[getter]
    fn last_child(&self, py: Python<'_>) -> PyResult<Option<Node>> {
        let guard = self.doc.read_gil(py)?;
        Ok(guard.doc().last_child(self.id).map(|cid| Node {
            doc: Arc::clone(&self.doc),
            id: cid,
        }))
    }

    /// The next sibling node, or None.
    #[getter]
    fn next_sibling(&self, py: Python<'_>) -> PyResult<Option<Node>> {
        let guard = self.doc.read_gil(py)?;
        Ok(guard.doc().next_sibling(self.id).map(|sid| Node {
            doc: Arc::clone(&self.doc),
            id: sid,
        }))
    }

    /// The previous sibling node, or None.
    #[getter]
    fn previous_sibling(&self, py: Python<'_>) -> PyResult<Option<Node>> {
        let guard = self.doc.read_gil(py)?;
        Ok(guard.doc().previous_sibling(self.id).map(|sid| Node {
            doc: Arc::clone(&self.doc),
            id: sid,
        }))
    }

    /// The namespace declarations on this element as (prefix, uri) pairs.
    #[getter]
    fn namespace_declarations(&self, py: Python<'_>) -> PyResult<Vec<(Option<String>, String)>> {
        let guard = self.doc.read_gil(py)?;
        let mut out = Vec::new();
        guard.doc().for_each_ns_decl(self.id, |p, u| {
            let prefix = if p.is_empty() {
                None
            } else {
                Some(p.to_string())
            };
            out.push((prefix, u.to_string()));
        });
        Ok(out)
    }

    /// In-scope namespace declarations for this element, outermost first.
    fn nsmap(&self, py: Python<'_>) -> PyResult<Vec<(Option<String>, String)>> {
        let guard = self.doc.read_gil(py)?;
        let doc = guard.doc();
        let mut chain: Vec<NodeId> = Vec::new();
        let mut cur = Some(self.id);
        while let Some(id) = cur {
            if doc.node_kind_tag_of(id) == Some(NodeKindTag::Element) {
                chain.push(id);
                cur = doc.parent(id);
            } else {
                break;
            }
        }
        let mut pairs = Vec::new();
        for &id in chain.iter().rev() {
            doc.for_each_ns_decl(id, |p, u| {
                let prefix = if p.is_empty() {
                    None
                } else {
                    Some(p.to_string())
                };
                pairs.push((prefix, u.to_string()));
            });
        }
        Ok(pairs)
    }

    /// Set the content of a Text, CDATA, or Comment node in place.
    fn set_text(&self, py: Python<'_>, content: &str) -> PyResult<()> {
        let mut guard = self.doc.write_gil(py)?;
        guard.with_doc_mut(|_input, doc| match doc.node_kind_mut(self.id) {
            Some(NodeKind::Text(t)) => {
                check_xml_string_compatible(content)?;
                *t = std::borrow::Cow::Owned(content.to_string());
                Ok(())
            }
            Some(NodeKind::CData(t)) => {
                check_xml_string_compatible(content)?;
                *t = std::borrow::Cow::Owned(content.to_string());
                Ok(())
            }
            Some(NodeKind::Comment(t)) => {
                check_xml_string_compatible(content)?;
                *t = std::borrow::Cow::Owned(content.to_string());
                Ok(())
            }
            _ => Err(PyValueError::new_err(
                "Node is not a text, cdata, or comment node",
            )),
        })
    }

    /// The content of a Comment node, or None for other node kinds.
    #[getter]
    fn comment_text(&self, py: Python<'_>) -> PyResult<Option<String>> {
        let guard = self.doc.read_gil(py)?;
        Ok(guard.doc().comment_text(self.id).map(str::to_string))
    }

    /// The target of a ProcessingInstruction node, or None for other kinds.
    #[getter]
    fn pi_target(&self, py: Python<'_>) -> PyResult<Option<String>> {
        let guard = self.doc.read_gil(py)?;
        Ok(guard.doc().pi_parts(self.id).map(|(t, _)| t.to_string()))
    }

    /// The data of a ProcessingInstruction node, or None.
    #[getter]
    fn pi_data(&self, py: Python<'_>) -> PyResult<Option<String>> {
        let guard = self.doc.read_gil(py)?;
        Ok(guard
            .doc()
            .pi_parts(self.id)
            .and_then(|(_, d)| d.map(str::to_string)))
    }

    /// Set the XML-compatible data of a ProcessingInstruction node.
    #[pyo3(signature = (data=None))]
    fn set_pi_data(&self, py: Python<'_>, data: Option<&str>) -> PyResult<()> {
        let mut guard = self.doc.write_gil(py)?;
        guard.with_doc_mut(|_input, doc| match doc.node_kind_mut(self.id) {
            Some(NodeKind::ProcessingInstruction(pi)) => {
                if let Some(data) = data {
                    check_xml_string_compatible(data)?;
                }
                pi.data = data.map(|d| std::borrow::Cow::Owned(d.to_string()));
                Ok(())
            }
            _ => Err(PyValueError::new_err(
                "Node is not a processing instruction",
            )),
        })
    }

    /// Rename an element node's qualified name in place.
    #[pyo3(signature = (local_name, namespace_uri=None, prefix=None))]
    fn set_qname(
        &self,
        py: Python<'_>,
        local_name: &str,
        namespace_uri: Option<&str>,
        prefix: Option<&str>,
    ) -> PyResult<()> {
        let mut guard = self.doc.write_gil(py)?;
        guard.with_doc_mut(|_input, doc| match doc.element_mut(self.id) {
            Some(el) => {
                validate_ncname(local_name, "element")?;
                let prefix = validate_qname_parts(namespace_uri, prefix)?;
                el.name = match (namespace_uri, prefix) {
                    (Some(ns), Some(p)) => {
                        UQName::full(p.to_string(), ns.to_string(), local_name.to_string())
                    }
                    (Some(ns), None) => {
                        UQName::with_namespace(ns.to_string(), local_name.to_string())
                    }
                    _ => UQName::local(local_name.to_string()),
                };
                Ok(())
            }
            None => Err(PyValueError::new_err("Node is not an element")),
        })
    }

    /// The line number of this node in the source document (1-based).
    #[getter]
    fn line(&self, py: Python<'_>) -> PyResult<usize> {
        let guard = self.doc.read_gil(py)?;
        let byte_pos = match guard.doc().node_range(self.id) {
            Some(r) => r.start,
            None => return Ok(1),
        };
        if guard.input().is_empty() || byte_pos == 0 {
            return Ok(1);
        }
        Ok(guard.input().as_bytes()[..byte_pos]
            .iter()
            .filter(|&&b| b == b'\n')
            .count()
            + 1)
    }

    /// The column number of this node in the source document (1-based).
    #[getter]
    fn column(&self, py: Python<'_>) -> PyResult<usize> {
        let guard = self.doc.read_gil(py)?;
        let byte_pos = match guard.doc().node_range(self.id) {
            Some(r) => r.start,
            None => return Ok(1),
        };
        if guard.input().is_empty() || byte_pos == 0 {
            return Ok(1);
        }
        let bytes = &guard.input().as_bytes()[..byte_pos];
        Ok(match bytes.iter().rposition(|&b| b == b'\n') {
            Some(nl_pos) => byte_pos - nl_pos,
            None => byte_pos + 1,
        })
    }

    /// The byte range (start, end) of this node in the original source, or None.
    #[getter]
    fn source_range(&self, py: Python<'_>) -> PyResult<Option<(usize, usize)>> {
        let guard = self.doc.read_gil(py)?;
        Ok(guard.doc().node_range(self.id).map(|r| (r.start, r.end)))
    }

    /// The original source text of this node, or None.
    #[getter]
    fn source(&self, py: Python<'_>) -> PyResult<Option<String>> {
        let guard = self.doc.read_gil(py)?;
        match guard.doc().node_range(self.id) {
            Some(range) if range.end <= guard.input().len() => {
                Ok(Some(guard.input()[range].to_string()))
            }
            _ => Ok(None),
        }
    }

    /// Serialize this node and its subtree to XML.
    fn to_xml(&self, py: Python<'_>) -> PyResult<String> {
        let detached = DocLock::enter_detached(&self.doc, py)?;
        let id = self.id;
        py.detach(move || {
            let guard = detached.try_read()?;
            Ok(guard.doc().node_to_xml(id))
        })
        .map_err(lock_err_to_pyerr)
    }

    /// Serialize this node and its subtree to XML with formatting options.
    #[pyo3(signature = (indent=None, expand_empty_elements=false))]
    fn to_xml_with_options(
        &self,
        py: Python<'_>,
        indent: Option<&str>,
        expand_empty_elements: bool,
    ) -> PyResult<String> {
        let opts = make_write_options(indent, expand_empty_elements, false);
        let detached = DocLock::enter_detached(&self.doc, py)?;
        let id = self.id;
        py.detach(move || {
            let guard = detached.try_read()?;
            Ok(guard.doc().node_to_xml_with_options(id, &opts))
        })
        .map_err(lock_err_to_pyerr)
    }

    /// Serialize this node standalone (with inherited ancestor namespaces).
    #[pyo3(signature = (indent=None, expand_empty_elements=false))]
    fn to_xml_standalone<'py>(
        &self,
        py: Python<'py>,
        indent: Option<&str>,
        expand_empty_elements: bool,
    ) -> PyResult<Bound<'py, PyString>> {
        let opts = make_write_options(indent, expand_empty_elements, false);
        self.serialize_standalone_bytes_into_scratch(py, &opts, false)?;
        Ok(SERIALIZE_SCRATCH_BYTES.with(|cell| {
            let mut buf = cell.borrow_mut();
            // SAFETY: `write_node_standalone_bytes` writes valid UTF-8.
            let text = unsafe { std::str::from_utf8_unchecked(&buf) };
            let s = PyString::new(py, text);
            release_scratch_bytes(&mut buf);
            s
        }))
    }

    /// `to_xml_standalone` delivered as `bytes` in a single pass.
    #[pyo3(signature = (indent=None, expand_empty_elements=false, ascii=true))]
    fn to_xml_bytes_standalone<'py>(
        &self,
        py: Python<'py>,
        indent: Option<&str>,
        expand_empty_elements: bool,
        ascii: bool,
    ) -> PyResult<Bound<'py, PyBytes>> {
        let opts = make_write_options(indent, expand_empty_elements, false);
        self.serialize_standalone_bytes_into_scratch(py, &opts, ascii)?;
        Ok(SERIALIZE_SCRATCH_BYTES.with(|cell| {
            let mut buf = cell.borrow_mut();
            let out = PyBytes::new(py, &buf);
            release_scratch_bytes(&mut buf);
            out
        }))
    }

    /// Does any element in this subtree carry a bare name (no prefix and no
    /// namespace) while a non-empty default namespace is in effect?
    #[pyo3(signature = (inherited_default=None))]
    fn has_bare_name_under_default_namespace(
        &self,
        py: Python<'_>,
        inherited_default: Option<&str>,
    ) -> PyResult<bool> {
        let guard = self.doc.read_gil(py)?;
        Ok(has_bare_name_under_default_ns_doc(
            guard.doc(),
            self.id,
            inherited_default,
        ))
    }

    /// Find descendant elements by local tag name.
    fn get_elements_by_tag_name(&self, py: Python<'_>, name: &str) -> PyResult<Vec<Node>> {
        let guard = self.doc.read_gil(py)?;
        Ok(guard
            .doc()
            .get_elements_by_tag_name(name)
            .into_iter()
            .map(|nid| Node {
                doc: Arc::clone(&self.doc),
                id: nid,
            })
            .collect())
    }

    /// Find descendant elements by namespace URI and local tag name.
    fn get_elements_by_tag_name_ns(
        &self,
        py: Python<'_>,
        namespace_uri: &str,
        name: &str,
    ) -> PyResult<Vec<Node>> {
        let guard = self.doc.read_gil(py)?;
        Ok(guard
            .doc()
            .get_elements_by_tag_name_ns(namespace_uri, name)
            .into_iter()
            .map(|nid| Node {
                doc: Arc::clone(&self.doc),
                id: nid,
            })
            .collect())
    }

    /// Find the first direct child element matching the given namespace URI and local name.
    fn first_child_element_by_name_ns(
        &self,
        py: Python<'_>,
        namespace_uri: &str,
        local_name: &str,
    ) -> PyResult<Option<Node>> {
        let guard = self.doc.read_gil(py)?;
        Ok(guard
            .doc()
            .first_child_element_by_name_ns(self.id, namespace_uri, local_name)
            .map(|nid| Node {
                doc: Arc::clone(&self.doc),
                id: nid,
            }))
    }

    /// Find all direct child elements matching the given namespace URI and local name.
    fn child_elements_by_name_ns(
        &self,
        py: Python<'_>,
        namespace_uri: &str,
        local_name: &str,
    ) -> PyResult<Vec<Node>> {
        let guard = self.doc.read_gil(py)?;
        Ok(guard
            .doc()
            .child_elements_by_name_ns(self.id, namespace_uri, local_name)
            .into_iter()
            .map(|nid| Node {
                doc: Arc::clone(&self.doc),
                id: nid,
            })
            .collect())
    }

    /// Check whether this element matches the given namespace URI and local name.
    fn matches_name_ns(
        &self,
        py: Python<'_>,
        namespace_uri: &str,
        local_name: &str,
    ) -> PyResult<bool> {
        let guard = self.doc.read_gil(py)?;
        Ok(guard
            .doc()
            .element_qname_parts(self.id)
            .is_some_and(|(ns, _, local)| ns == Some(namespace_uri) && local == local_name))
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        let guard = self.doc.read_gil(py)?;
        let doc = guard.doc();
        match doc.node_kind_tag_of(self.id) {
            Some(NodeKindTag::Element) => {
                let (_, pfx, local) = doc.element_qname_parts(self.id).unwrap();
                match pfx {
                    Some(p) => Ok(format!("Node(<{}:{}>)", p, local)),
                    None => Ok(format!("Node(<{}>)", local)),
                }
            }
            Some(NodeKindTag::Text) => {
                let t = doc.text_content(self.id).unwrap_or("");
                let preview: String = t.chars().take(30).collect();
                Ok(format!("Node(text='{}')", preview))
            }
            Some(NodeKindTag::Comment) => {
                let c = doc.comment_text(self.id).unwrap_or("");
                let preview: String = c.chars().take(30).collect();
                Ok(format!("Node(comment='{}')", preview))
            }
            Some(NodeKindTag::Document) => Ok("Node(document)".into()),
            Some(NodeKindTag::CData) => {
                let cd = doc.text_content(self.id).unwrap_or("");
                let preview: String = cd.chars().take(30).collect();
                Ok(format!("Node(cdata='{}')", preview))
            }
            Some(NodeKindTag::ProcessingInstruction) => {
                let (target, _) = doc.pi_parts(self.id).unwrap();
                Ok(format!("Node(pi='{}')", target))
            }
            Some(NodeKindTag::Attribute) => match doc.node_kind(self.id) {
                Some(NodeKind::Attribute(q, _)) => {
                    Ok(format!("Node(attr='{}')", q.prefixed_name()))
                }
                _ => Ok("Node(invalid)".into()),
            },
            None => Ok("Node(invalid)".into()),
        }
    }

    fn __str__(&self, py: Python<'_>) -> PyResult<String> {
        self.to_xml(py)
    }

    /// Number of child nodes.
    fn __len__(&self, py: Python<'_>) -> PyResult<usize> {
        let guard = self.doc.read_gil(py)?;
        Ok(guard.doc().children_count(self.id))
    }

    /// Iterate over child nodes.
    fn __iter__(&self, py: Python<'_>) -> PyResult<NodeIterator> {
        let guard = self.doc.read_gil(py)?;
        let children: Vec<NodeId> = guard.doc().children(self.id);
        Ok(NodeIterator {
            doc: Arc::clone(&self.doc),
            ids: children,
            index: 0,
        })
    }

    /// Get a child node by index.
    fn __getitem__(&self, py: Python<'_>, index: isize) -> PyResult<Node> {
        let guard = self.doc.read_gil(py)?;
        let children = guard.doc().children(self.id);
        let len = children.len() as isize;
        let idx = if index < 0 { len + index } else { index };
        if idx < 0 || idx >= len {
            return Err(PyIndexError::new_err("child index out of range"));
        }
        Ok(Node {
            doc: Arc::clone(&self.doc),
            id: children[idx as usize],
        })
    }

    fn __bool__(&self) -> bool {
        true
    }
}

// ---------------------------------------------------------------------------
// ElementBase (`_Element`) -- native freelist etree element proxy
// ---------------------------------------------------------------------------

static COMMENT_FACTORY: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static PI_FACTORY: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static SET_TAG_CB: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static SET_TEXT_CB: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static SET_TAIL_CB: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static ETREE_XML_SYNTAX_ERROR: PyOnceLock<Py<pyo3::types::PyType>> = PyOnceLock::new();
static ELEMENT_TYPE: PyOnceLock<Py<pyo3::types::PyType>> = PyOnceLock::new();

struct ColdElementMethods {
    repr: Py<PyAny>,
    attrib: Py<PyAny>,
    set: Py<PyAny>,
    setitem: Py<PyAny>,
    delitem: Py<PyAny>,
    index: Py<PyAny>,
    insert: Py<PyAny>,
    remove: Py<PyAny>,
    replace: Py<PyAny>,
    addnext: Py<PyAny>,
    addprevious: Py<PyAny>,
    makeelement: Py<PyAny>,
    itersiblings: Py<PyAny>,
    iterancestors: Py<PyAny>,
    iterdescendants: Py<PyAny>,
    itertext: Py<PyAny>,
    getroottree: Py<PyAny>,
    xinclude: Py<PyAny>,
    xpath: Py<PyAny>,
    find: Py<PyAny>,
    findall: Py<PyAny>,
    findtext: Py<PyAny>,
    iterfind: Py<PyAny>,
}

static COLD_METHODS: PyOnceLock<ColdElementMethods> = PyOnceLock::new();

/// Register Python factory/setter callbacks used by `_Element` for Comment/PI
/// tags and `.tag`/`.text`/`.tail` mutations. Called once on `pyuppsala.etree` import.
#[pyfunction]
fn _register_element_helpers(
    py: Python<'_>,
    comment: Py<PyAny>,
    processing_instruction: Py<PyAny>,
    set_tag: Py<PyAny>,
    set_text: Py<PyAny>,
    set_tail: Py<PyAny>,
) -> PyResult<()> {
    let _ = COMMENT_FACTORY.set(py, comment);
    let _ = PI_FACTORY.set(py, processing_instruction);
    let _ = SET_TAG_CB.set(py, set_tag);
    let _ = SET_TEXT_CB.set(py, set_text);
    let _ = SET_TAIL_CB.set(py, set_tail);
    Ok(())
}

/// Register Python fallback implementations for cold `_Element` methods (such as
/// `attrib`, `xpath`, `xinclude`, and complex ElementPath queries). Called once
/// on `pyuppsala.etree` import.
#[pyfunction]
fn _register_element_cold_methods(py: Python<'_>, methods: &Bound<'_, PyDict>) -> PyResult<()> {
    let get = |k: &str| -> PyResult<Py<PyAny>> {
        methods
            .get_item(k)?
            .ok_or_else(|| PyValueError::new_err(format!("missing cold method helper: {}", k)))
            .map(|v| v.unbind())
    };
    let cold = ColdElementMethods {
        repr: get("repr")?,
        attrib: get("attrib")?,
        set: get("set")?,
        setitem: get("setitem")?,
        delitem: get("delitem")?,
        index: get("index")?,
        insert: get("insert")?,
        remove: get("remove")?,
        replace: get("replace")?,
        addnext: get("addnext")?,
        addprevious: get("addprevious")?,
        makeelement: get("makeelement")?,
        itersiblings: get("itersiblings")?,
        iterancestors: get("iterancestors")?,
        iterdescendants: get("iterdescendants")?,
        itertext: get("itertext")?,
        getroottree: get("getroottree")?,
        xinclude: get("xinclude")?,
        xpath: get("xpath")?,
        find: get("find")?,
        findall: get("findall")?,
        findtext: get("findtext")?,
        iterfind: get("iterfind")?,
    };
    let _ = COLD_METHODS.set(py, cold);
    Ok(())
}

/// Register `pyuppsala.etree.XMLSyntaxError` so native etree parse fast paths
/// raise the exact lxml-compatible exception class directly.
#[pyfunction]
fn _register_etree_exceptions(
    py: Python<'_>,
    xml_syntax_error: Py<pyo3::types::PyType>,
) -> PyResult<()> {
    let _ = ETREE_XML_SYNTAX_ERROR.set(py, xml_syntax_error);
    Ok(())
}

#[inline]
fn cold_methods(py: Python<'_>) -> PyResult<&ColdElementMethods> {
    COLD_METHODS
        .get(py)
        .ok_or_else(|| PyRuntimeError::new_err("etree cold methods not registered"))
}

fn call_setter(
    cell: &PyOnceLock<Py<PyAny>>,
    slf: Bound<'_, ElementBase>,
    value: Bound<'_, PyAny>,
) -> PyResult<()> {
    let py = slf.py();
    let cb = cell
        .get(py)
        .ok_or_else(|| PyRuntimeError::new_err("etree element helpers not registered"))?;
    cb.call1(py, (slf, value))?;
    Ok(())
}

fn registered_factory(py: Python<'_>, cell: &PyOnceLock<Py<PyAny>>) -> PyResult<Py<PyAny>> {
    cell.get(py)
        .map(|f| f.clone_ref(py))
        .ok_or_else(|| PyRuntimeError::new_err("etree element helpers not registered"))
}

/// Register the Python `_Element` type object for native proxy construction.
#[pyfunction]
fn _register_element_type(py: Python<'_>, element_type: Py<pyo3::types::PyType>) -> PyResult<()> {
    let _ = ELEMENT_TYPE.set(py, element_type);
    Ok(())
}

/// Singleton empty iterator returned by `_Element.__iter__` on leaf elements
/// and by `_Element.iter(tag)` when a namespace URI does not exist in the doc.
#[pyclass(frozen, name = "_EmptyIterator")]
struct EmptyIterator;

#[pymethods]
impl EmptyIterator {
    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }
    fn __next__(&self) -> Option<Py<PyAny>> {
        None
    }
}

static EMPTY_ITER: PyOnceLock<Py<EmptyIterator>> = PyOnceLock::new();

#[inline]
fn empty_iter(py: Python<'_>) -> PyResult<Py<PyAny>> {
    if let Some(it) = EMPTY_ITER.get(py) {
        return Ok(it.clone_ref(py).into_any());
    }
    let created = Py::new(py, EmptyIterator)?;
    let _ = EMPTY_ITER.set(py, created.clone_ref(py));
    Ok(created.into_any())
}

/// Native, frozen, freelist-pooled etree `_Element` view over a node in a `Document`.
///
/// Marked `frozen` so PyO3 eliminates runtime `PyClassBorrowChecker` checks on
/// every `.tag`, `__len__`, `__iter__`, `.get`, etc. Compact 24-byte layout.
#[pyclass(frozen, weakref, name = "_Element", freelist = 4096)]
struct ElementBase {
    holder: UnsafeCell<Py<DocHolderBase>>,
    node_id: Cell<usize>,
    self_ptr: Cell<*mut pyo3::ffi::PyObject>,
}

// SAFETY: `holder`/`node_id`/`self_ptr` are only ever read/written while holding the Python GIL.
unsafe impl Send for ElementBase {}
unsafe impl Sync for ElementBase {}

impl Drop for ElementBase {
    fn drop(&mut self) {
        let ptr = self.self_ptr.get();
        if ptr.is_null() {
            return;
        }
        // CPython `tp_dealloc` always runs with the GIL held.
        // `DocHolderBase` is `frozen`, so `get()` needs neither `Python::attach`
        // nor any runtime RefCell borrow check!
        let state = unsafe { &mut *self.holder_ref().state.get() };
        let nid = self.node_id.get();
        if let Some(slot) = state.proxies.get_mut(nid) {
            if *slot == ptr {
                *slot = std::ptr::null_mut();
                state.live_count = state.live_count.saturating_sub(1);
            }
        }
    }
}

impl ElementBase {
    #[inline(always)]
    fn holder_py(&self) -> &Py<DocHolderBase> {
        // SAFETY: only accessed under the GIL; never mutably aliased across calls.
        unsafe { &*self.holder.get() }
    }

    #[inline(always)]
    fn holder_ref(&self) -> &DocHolderBase {
        self.holder_py().get()
    }

    #[inline(always)]
    unsafe fn set_holder_py(&self, new_holder: Py<DocHolderBase>) {
        *self.holder.get() = new_holder;
    }

    #[inline(always)]
    fn snapshot_holder_and_id(&self, py: Python<'_>) -> (Py<DocHolderBase>, NodeId) {
        (
            self.holder_py().clone_ref(py),
            NodeId::new(self.node_id.get()),
        )
    }

    #[inline(always)]
    fn shared_doc(&self) -> SharedDoc {
        Arc::clone(&self.holder_ref().shared)
    }

    #[inline(always)]
    fn node_handle(&self) -> Node {
        Node {
            doc: self.shared_doc(),
            id: NodeId::new(self.node_id.get()),
        }
    }

    fn sibling_proxy(&self, py: Python<'_>, next: bool) -> PyResult<Option<Py<PyAny>>> {
        let (holder, id) = self.snapshot_holder_and_id(py);
        let sibling = {
            let guard = holder.get().shared.read_gil(py)?;
            if next {
                guard.doc().next_content_sibling(id)
            } else {
                guard.doc().prev_content_sibling(id)
            }
        };
        match sibling {
            Some(sid) => Ok(Some(DocHolderBase::proxy_for_id(
                holder.bind(py),
                sid.index(),
            )?)),
            None => Ok(None),
        }
    }
}

#[pymethods]
impl ElementBase {
    #[new]
    #[pyo3(signature = (holder, node=None, node_id=0))]
    fn new(
        py: Python<'_>,
        holder: Py<DocHolderBase>,
        node: Option<Py<Node>>,
        node_id: usize,
    ) -> PyResult<Self> {
        let id = match node {
            Some(node) => node.bind(py).borrow().id.index(),
            None => node_id,
        };
        Ok(ElementBase {
            holder: UnsafeCell::new(holder),
            node_id: Cell::new(id),
            self_ptr: Cell::new(std::ptr::null_mut()),
        })
    }

    #[getter(_holder)]
    fn get_holder(&self, py: Python<'_>) -> Py<DocHolderBase> {
        self.holder_py().clone_ref(py)
    }

    #[setter(_holder)]
    fn set_holder(&self, value: Py<DocHolderBase>) {
        unsafe { self.set_holder_py(value) };
    }

    #[getter(_node)]
    fn get_node(&self, py: Python<'_>) -> PyResult<Py<Node>> {
        Py::new(py, self.node_handle())
    }

    #[setter(_node)]
    fn set_node(&self, py: Python<'_>, value: Py<Node>) {
        let node = value.bind(py).borrow();
        self.node_id.set(node.id.index());
    }

    #[getter(_id)]
    fn get_id(&self) -> usize {
        self.node_id.get()
    }

    #[setter(_id)]
    fn set_id(&self, value: usize) {
        self.node_id.set(value);
    }

    fn __len__(&self, py: Python<'_>) -> PyResult<usize> {
        let (holder, id) = self.snapshot_holder_and_id(py);
        let guard = holder.get().shared.read_gil(py)?;
        Ok(guard.doc().content_child_count(id))
    }

    /// Element tag in Clark `{uri}local` notation (or Comment/PI factory).
    #[getter(tag)]
    fn get_tag(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let missed: Option<(u16, Option<String>, String)>;
        let mut non_element_kind = 0u8;
        let (holder, id) = self.snapshot_holder_and_id(py);
        let h_ref = holder.get();
        {
            let guard = h_ref.shared.read_gil(py)?;
            let doc = guard.doc();
            if let Some((ns_id, ns, local)) = doc.element_ns_id_and_local(id) {
                if let Some(s) = h_ref.lookup_tag_fast(py, ns_id, ns, local) {
                    return Ok(s.into_any());
                }
                missed = Some((ns_id, ns.map(str::to_owned), local.to_string()));
            } else {
                non_element_kind = match doc.node_kind_tag_of(id) {
                    Some(NodeKindTag::Comment) => 1,
                    Some(NodeKindTag::ProcessingInstruction) => 2,
                    None => 3,
                    _ => 0,
                };
                missed = None;
            }
        }
        if let Some((ns_id, ns, local)) = missed {
            let interned = h_ref.intern_tag_fast(py, ns_id, ns.as_deref(), &local)?;
            return Ok(interned.into_any());
        }
        match non_element_kind {
            1 => registered_factory(py, &COMMENT_FACTORY),
            2 => registered_factory(py, &PI_FACTORY),
            3 => Err(PyValueError::new_err("Invalid node")),
            _ => Ok(py.None()),
        }
    }

    #[setter(tag)]
    fn set_tag(slf: Bound<'_, Self>, value: Bound<'_, PyAny>) -> PyResult<()> {
        call_setter(&SET_TAG_CB, slf, value)
    }

    /// Leading text/CDATA run (or Comment/PI body), single-lock zero-materialization.
    #[getter(text)]
    fn get_text(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let (holder, id) = self.snapshot_holder_and_id(py);
        let guard = holder.get().shared.read_gil(py)?;
        let doc = guard.doc();
        match doc.node_kind_tag_of(id) {
            Some(NodeKindTag::Element) => {
                let Some(fc) = doc.first_child(id) else {
                    return Ok(py.None());
                };
                let Some(first_str) = doc.text_content(fc) else {
                    return Ok(py.None());
                };
                let next = doc.next_sibling(fc);
                if next.is_none() || next.and_then(|n| doc.text_content(n)).is_none() {
                    return Ok(PyString::new(py, first_str).into_any().unbind());
                }
                let mut combined = String::from(first_str);
                let mut cur = next;
                while let Some(cid) = cur {
                    match doc.text_content(cid) {
                        Some(s) => {
                            combined.push_str(s);
                            cur = doc.next_sibling(cid);
                        }
                        None => break,
                    }
                }
                Ok(PyString::new(py, &combined).into_any().unbind())
            }
            Some(NodeKindTag::Comment) => match doc.comment_text(id) {
                Some(s) => Ok(PyString::new(py, s).into_any().unbind()),
                None => Ok(py.None()),
            },
            Some(NodeKindTag::ProcessingInstruction) => match doc.pi_parts(id).and_then(|(_, d)| d)
            {
                Some(s) => Ok(PyString::new(py, s).into_any().unbind()),
                None => Ok(py.None()),
            },
            _ => Ok(py.None()),
        }
    }

    #[setter(text)]
    fn set_text(slf: Bound<'_, Self>, value: Bound<'_, PyAny>) -> PyResult<()> {
        call_setter(&SET_TEXT_CB, slf, value)
    }

    /// Trailing text/CDATA run, single-lock zero-materialization.
    #[getter(tail)]
    fn get_tail(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let (holder, id) = self.snapshot_holder_and_id(py);
        let guard = holder.get().shared.read_gil(py)?;
        let doc = guard.doc();
        let Some(first_sib) = doc.next_sibling(id) else {
            return Ok(py.None());
        };
        let Some(first_str) = doc.text_content(first_sib) else {
            return Ok(py.None());
        };
        let next = doc.next_sibling(first_sib);
        if next.is_none() || next.and_then(|n| doc.text_content(n)).is_none() {
            return Ok(PyString::new(py, first_str).into_any().unbind());
        }
        let mut combined = String::from(first_str);
        let mut cur = next;
        while let Some(sid) = cur {
            match doc.text_content(sid) {
                Some(s) => {
                    combined.push_str(s);
                    cur = doc.next_sibling(sid);
                }
                None => break,
            }
        }
        Ok(PyString::new(py, &combined).into_any().unbind())
    }

    #[setter(tail)]
    fn set_tail(slf: Bound<'_, Self>, value: Bound<'_, PyAny>) -> PyResult<()> {
        call_setter(&SET_TAIL_CB, slf, value)
    }

    /// Remove all subelements, attributes, and text (and optionally tail) from this element.
    #[pyo3(signature = (*, keep_tail=false))]
    fn clear(&self, py: Python<'_>, keep_tail: bool) -> PyResult<()> {
        let (holder, id) = self.snapshot_holder_and_id(py);
        let mut guard = holder.get().shared.write_gil(py)?;
        guard.with_doc_mut(|_input, doc| clear_element_contents(doc, id, keep_tail));
        Ok(())
    }

    /// Return an attribute value by etree key, or `default` when absent.
    #[pyo3(signature = (key, default=None))]
    fn get(
        &self,
        py: Python<'_>,
        key: Bound<'_, PyAny>,
        default: Option<Py<PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        if let Ok(key_str) = key.cast::<PyString>() {
            let s = pystr_as_str(py, key_str)?;
            let (ns, local) =
                validate_key_borrowed(s, validate_ncname, check_xml_string_compatible)?;
            let (holder, id) = self.snapshot_holder_and_id(py);
            let guard = holder.get().shared.read_gil(py)?;
            return match guard.doc().get_attribute_exact(id, ns, local) {
                Some(v) => Ok(PyString::new(py, v).into_any().unbind()),
                None => Ok(default.unwrap_or_else(|| py.None())),
            };
        }
        let (ns, local) = split_etree_key_py(&key)?;
        let (holder, id) = self.snapshot_holder_and_id(py);
        let guard = holder.get().shared.read_gil(py)?;
        match guard.doc().get_attribute_exact(id, ns.as_deref(), &local) {
            Some(v) => Ok(PyString::new(py, v).into_any().unbind()),
            None => Ok(default.unwrap_or_else(|| py.None())),
        }
    }

    /// Return attribute names in document order, in Clark notation.
    fn keys(&self, py: Python<'_>) -> PyResult<Py<PyList>> {
        let (holder, id) = self.snapshot_holder_and_id(py);
        let guard = holder.get().shared.read_gil(py)?;
        let list = PyList::empty(py);
        let mut buf = String::new();
        let mut err: Option<PyErr> = None;
        guard.doc().for_each_attribute(id, |ns, local, _| {
            if err.is_some() {
                return;
            }
            let s = match ns {
                Some(uri) if !uri.is_empty() => {
                    buf.clear();
                    buf.push('{');
                    buf.push_str(uri);
                    buf.push('}');
                    buf.push_str(local);
                    PyString::new(py, &buf)
                }
                _ => PyString::new(py, local),
            };
            if let Err(e) = list.append(s) {
                err = Some(e);
            }
        });
        if let Some(e) = err {
            return Err(e);
        }
        Ok(list.unbind())
    }

    /// Return attribute values in document order.
    fn values(&self, py: Python<'_>) -> PyResult<Py<PyList>> {
        let (holder, id) = self.snapshot_holder_and_id(py);
        let guard = holder.get().shared.read_gil(py)?;
        let list = PyList::empty(py);
        let mut err: Option<PyErr> = None;
        guard.doc().for_each_attribute(id, |_, _, val| {
            if err.is_some() {
                return;
            }
            if let Err(e) = list.append(PyString::new(py, val)) {
                err = Some(e);
            }
        });
        if let Some(e) = err {
            return Err(e);
        }
        Ok(list.unbind())
    }

    /// Return `(name, value)` attribute pairs in document order.
    fn items(&self, py: Python<'_>) -> PyResult<Py<PyList>> {
        let (holder, id) = self.snapshot_holder_and_id(py);
        let guard = holder.get().shared.read_gil(py)?;
        let list = PyList::empty(py);
        let mut buf = String::new();
        let mut err: Option<PyErr> = None;
        guard.doc().for_each_attribute(id, |ns, local, val| {
            if err.is_some() {
                return;
            }
            let k = match ns {
                Some(uri) if !uri.is_empty() => {
                    buf.clear();
                    buf.push('{');
                    buf.push_str(uri);
                    buf.push('}');
                    buf.push_str(local);
                    PyString::new(py, &buf)
                }
                _ => PyString::new(py, local),
            };
            let v = PyString::new(py, val);
            match PyTuple::new(py, [k.as_any(), v.as_any()]) {
                Ok(pair) => {
                    if let Err(e) = list.append(pair) {
                        err = Some(e);
                    }
                }
                Err(e) => err = Some(e),
            }
        });
        if let Some(e) = err {
            return Err(e);
        }
        Ok(list.unbind())
    }

    /// Count this element and all descendants matching `tag` natively in Rust
    /// without allocating Python element proxies.
    #[pyo3(signature = (tag=None))]
    fn fast_count(&self, py: Python<'_>, tag: Option<Bound<'_, PyAny>>) -> PyResult<usize> {
        let filter = desc_filter_from_py_tag(tag.as_ref())?;
        let shared = self.shared_doc();
        let start = NodeId::new(self.node_id.get());
        let detached = DocLock::enter_detached(&shared, py)?;
        py.detach(move || {
            let guard = detached.try_read()?;
            let (mode, ns, local) = filter.as_scan_args();
            Ok(guard
                .doc()
                .count_descendants_matching(start, mode, ns, local))
        })
        .map_err(lock_err_to_pyerr)
    }

    /// Return `True` if this element or any descendant matches `tag`, stopping
    /// at the first match without allocating Python element proxies.
    #[pyo3(signature = (tag=None))]
    fn fast_has(&self, py: Python<'_>, tag: Option<Bound<'_, PyAny>>) -> PyResult<bool> {
        let filter = desc_filter_from_py_tag(tag.as_ref())?;
        let shared = self.shared_doc();
        let start = NodeId::new(self.node_id.get());
        let detached = DocLock::enter_detached(&shared, py)?;
        py.detach(move || {
            let guard = detached.try_read()?;
            let (mode, ns, local) = filter.as_scan_args();
            let mut one = Vec::with_capacity(1);
            guard
                .doc()
                .scan_descendants_matching(start, mode, ns, local, 1, &mut one);
            Ok(!one.is_empty())
        })
        .map_err(lock_err_to_pyerr)
    }

    /// Sum integer values of attribute `key` across matching elements in this
    /// subtree natively in Rust. Missing attributes are skipped; non-integer
    /// values raise `ValueError`.
    #[pyo3(signature = (key, tag=None))]
    fn fast_sum_int_attr(
        &self,
        py: Python<'_>,
        key: Bound<'_, PyAny>,
        tag: Option<Bound<'_, PyAny>>,
    ) -> PyResult<i64> {
        let (attr_ns, attr_local) = split_etree_key_py(&key)?;
        let filter = desc_filter_from_py_tag(tag.as_ref())?;
        let shared = self.shared_doc();
        let start = NodeId::new(self.node_id.get());
        let detached = DocLock::enter_detached(&shared, py)?;
        py.detach(move || {
            let guard = detached.try_read().map_err(BulkScanError::Runtime)?;
            sum_int_attr_detached(guard.doc(), start, &filter, attr_ns.as_deref(), &attr_local)
        })
        .map_err(BulkScanError::into_pyerr)
    }

    /// Collect values of attribute `key` from matching elements in document order
    /// natively in Rust, skipping elements that lack the attribute.
    #[pyo3(signature = (key, tag=None))]
    fn fast_collect_attr(
        &self,
        py: Python<'_>,
        key: Bound<'_, PyAny>,
        tag: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Vec<String>> {
        let (attr_ns, attr_local) = split_etree_key_py(&key)?;
        let filter = desc_filter_from_py_tag(tag.as_ref())?;
        let shared = self.shared_doc();
        let start = NodeId::new(self.node_id.get());
        let detached = DocLock::enter_detached(&shared, py)?;
        py.detach(move || {
            let guard = detached.try_read()?;
            Ok(collect_attr_detached(
                guard.doc(),
                start,
                &filter,
                attr_ns.as_deref(),
                &attr_local,
            ))
        })
        .map_err(lock_err_to_pyerr)
    }

    /// Collect stripped leading `.text` values from matching nodes in document
    /// order natively in Rust, skipping nodes without text.
    #[pyo3(signature = (tag=None))]
    fn fast_collect_text(
        &self,
        py: Python<'_>,
        tag: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Vec<String>> {
        let filter = desc_filter_from_py_tag(tag.as_ref())?;
        let shared = self.shared_doc();
        let start = NodeId::new(self.node_id.get());
        let detached = DocLock::enter_detached(&shared, py)?;
        py.detach(move || {
            let guard = detached.try_read()?;
            Ok(collect_text_detached(guard.doc(), start, &filter))
        })
        .map_err(lock_err_to_pyerr)
    }

    /// Collect `(key_attr_or_None, [stripped_value_texts])` tuples for fixed
    /// `group_tag -> item_tag[@key] -> value_tag` hierarchies (such as SAML
    /// `EntityAttributes`) in a single native pass.
    #[pyo3(signature = (group_tag, item_tag, key, value_tag))]
    fn fast_collect_grouped_text(
        &self,
        py: Python<'_>,
        group_tag: Bound<'_, PyAny>,
        item_tag: Bound<'_, PyAny>,
        key: Bound<'_, PyAny>,
        value_tag: Bound<'_, PyAny>,
    ) -> PyResult<Vec<(Option<String>, Vec<String>)>> {
        let group_filter = desc_filter_from_py_tag(Some(&group_tag))?;
        let item_filter = desc_filter_from_py_tag(Some(&item_tag))?;
        let value_filter = desc_filter_from_py_tag(Some(&value_tag))?;
        let (attr_ns, attr_local) = split_etree_key_py(&key)?;
        let shared = self.shared_doc();
        let start = NodeId::new(self.node_id.get());
        let detached = DocLock::enter_detached(&shared, py)?;
        py.detach(move || {
            let guard = detached.try_read()?;
            Ok(collect_grouped_text_detached(
                guard.doc(),
                start,
                &group_filter,
                &item_filter,
                attr_ns.as_deref(),
                &attr_local,
                &value_filter,
            ))
        })
        .map_err(lock_err_to_pyerr)
    }

    /// Mapping of in-scope prefixes to URIs (None key = default namespace).
    #[getter(nsmap)]
    fn get_nsmap(&self, py: Python<'_>) -> PyResult<Py<PyDict>> {
        let (holder, id) = self.snapshot_holder_and_id(py);
        let h_ref = holder.get();
        let guard = h_ref.shared.read_gil(py)?;
        let doc = guard.doc();
        let mut_gen = guard.mut_gen;

        if doc.node_kind_tag_of(id) != Some(NodeKindTag::Element) {
            return Ok(PyDict::new(py).unbind());
        }

        let parent_el = doc
            .parent(id)
            .filter(|&p| doc.node_kind_tag_of(p) == Some(NodeKindTag::Element));
        let has_own = doc.has_own_ns_decls(id);

        if let Some(pid) = parent_el {
            let cached = unsafe {
                let st = &*h_ref.state.get();
                if st.nsmap_cache_gen == mut_gen && st.nsmap_cache_node == Some(pid.index()) {
                    st.nsmap_cache_dict.as_ref().map(|d| d.clone_ref(py))
                } else {
                    None
                }
            };
            let base_dict = match cached {
                Some(d) => d.bind(py).copy()?,
                None => {
                    let built = build_nsmap_dict(py, h_ref, doc, pid)?;
                    let copy = built.copy()?;
                    let _old_cached = unsafe {
                        let st = &mut *h_ref.state.get();
                        st.nsmap_cache_node = Some(pid.index());
                        st.nsmap_cache_gen = mut_gen;
                        std::mem::replace(&mut st.nsmap_cache_dict, Some(built.unbind()))
                    };
                    copy
                }
            };
            if has_own {
                apply_own_ns_decls(py, h_ref, doc, id, &base_dict)?;
            }
            return Ok(base_dict.unbind());
        }

        let cached = unsafe {
            let st = &*h_ref.state.get();
            if st.nsmap_cache_gen == mut_gen && st.nsmap_cache_node == Some(id.index()) {
                st.nsmap_cache_dict.as_ref().map(|d| d.clone_ref(py))
            } else {
                None
            }
        };
        if let Some(d) = cached {
            return Ok(d.bind(py).copy()?.unbind());
        }
        let built = build_nsmap_dict(py, h_ref, doc, id)?;
        let copy = built.copy()?;
        let _old_cached = unsafe {
            let st = &mut *h_ref.state.get();
            st.nsmap_cache_node = Some(id.index());
            st.nsmap_cache_gen = mut_gen;
            std::mem::replace(&mut st.nsmap_cache_dict, Some(built.unbind()))
        };
        Ok(copy.unbind())
    }

    /// The namespace prefix of this element's tag, or None.
    #[getter(prefix)]
    fn get_prefix(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let (holder, id) = self.snapshot_holder_and_id(py);
        let guard = holder.get().shared.read_gil(py)?;
        match guard
            .doc()
            .element_qname_parts(id)
            .and_then(|(_, pfx, _)| pfx)
        {
            Some(p) => Ok(PyString::new(py, p).into_any().unbind()),
            None => Ok(py.None()),
        }
    }

    /// The 1-based source line of this element, or None for built nodes.
    #[getter(sourceline)]
    fn get_sourceline(&self, py: Python<'_>) -> PyResult<Option<usize>> {
        let (holder, id) = self.snapshot_holder_and_id(py);
        let guard = holder.get().shared.read_gil(py)?;
        let byte_pos = match guard.doc().node_range(id) {
            Some(r) => r.start,
            None => return Ok(Some(1)),
        };
        if guard.input().is_empty() || byte_pos == 0 {
            return Ok(Some(1));
        }
        let line = guard.input().as_bytes()[..byte_pos]
            .iter()
            .filter(|&&b| b == b'\n')
            .count()
            + 1;
        Ok(Some(line))
    }

    #[getter(base)]
    fn get_base(&self, py: Python<'_>) -> Py<PyAny> {
        py.None()
    }

    /// Native `_Element.iter(tag=None)` -- zero-alloc filter on PyString,
    /// flat compact scan, adaptive batching (`1 -> 16 -> 128`).
    #[pyo3(signature = (tag=None))]
    fn iter(&self, py: Python<'_>, tag: Option<Bound<'_, PyAny>>) -> PyResult<Py<PyAny>> {
        let (mode, tag_obj, ns_end, local_start, owned_ns, owned_local) =
            parse_iter_tag(py, tag.as_ref())?;
        let (holder, id) = self.snapshot_holder_and_id(py);
        let (use_compact, compact_pos, compact_end, compact_ns_id, mut_gen) = {
            let guard = holder.get().shared.read_gil(py)?;
            let doc = guard.doc();
            if let Some((start, end)) = doc.compact_subtree_range(id) {
                if mode == 2 {
                    let ns_str: Option<&str> = match &tag_obj {
                        Some(obj) => {
                            let s = pystr_as_str(py, obj.bind(py))?;
                            if ns_end > 0 {
                                Some(&s[1..ns_end])
                            } else {
                                None
                            }
                        }
                        None => owned_ns.as_deref(),
                    };
                    let ns_id = match ns_str {
                        None => COMPACT_NS_NONE,
                        Some(uri) => match doc.resolve_namespace_id(uri) {
                            Some(id) => id,
                            None => {
                                return empty_iter(py);
                            }
                        },
                    };
                    (true, start, end, ns_id, guard.mut_gen)
                } else {
                    (true, start, end, COMPACT_NS_NONE, guard.mut_gen)
                }
            } else {
                (false, 0, 0, COMPACT_NS_NONE, guard.mut_gen)
            }
        };
        let stack = if use_compact { Vec::new() } else { vec![id] };
        let it = Py::new(
            py,
            ProxyDescendantIterator {
                holder,
                mode,
                tag_obj,
                ns_end,
                local_start,
                owned_ns,
                owned_local,
                state: UnsafeCell::new(DescIterState {
                    root_id: id,
                    use_compact,
                    compact_pos,
                    compact_end,
                    compact_ns_id,
                    mut_gen,
                    stack,
                    buffer: Vec::new(),
                    buffer_index: 0,
                    batch_limit: 1,
                }),
            },
        )?;
        Ok(it.into_any())
    }

    /// Alias kept for internal compatibility.
    fn _iter_proxies(&self, py: Python<'_>, tag: Option<Bound<'_, PyAny>>) -> PyResult<Py<PyAny>> {
        self.iter(py, tag)
    }

    fn getparent(&self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        let (holder, id) = self.snapshot_holder_and_id(py);
        let parent_id = {
            let guard = holder.get().shared.read_gil(py)?;
            let doc = guard.doc();
            match doc.parent(id) {
                Some(p) if doc.node_kind_tag_of(p) != Some(NodeKindTag::Document) => Some(p),
                _ => None,
            }
        };
        match parent_id {
            Some(pid) => Ok(Some(DocHolderBase::proxy_for_id(
                holder.bind(py),
                pid.index(),
            )?)),
            None => Ok(None),
        }
    }

    fn getnext(&self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        self.sibling_proxy(py, true)
    }

    fn getprevious(&self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        self.sibling_proxy(py, false)
    }

    /// Native `__iter__`: returns singleton `EMPTY_ITER` for leaf elements
    /// (zero allocations!), else a frozen freelist-pooled `ProxyChildIterator`.
    fn __iter__(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let (holder, id) = self.snapshot_holder_and_id(py);
        let first = {
            let guard = holder.get().shared.read_gil(py)?;
            guard.doc().first_content_child(id)
        };
        match first {
            None => empty_iter(py),
            Some(cid) => Ok(Py::new(
                py,
                ProxyChildIterator {
                    holder,
                    next: Cell::new(Some(cid)),
                },
            )?
            .into_any()),
        }
    }

    fn _iter_children(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.__iter__(py)
    }

    fn _children_proxies(&self, py: Python<'_>) -> PyResult<Py<PyList>> {
        let (holder, id) = self.snapshot_holder_and_id(py);
        let ids = {
            let guard = holder.get().shared.read_gil(py)?;
            let mut ids = Vec::new();
            guard.doc().content_children_ids(id, &mut ids);
            ids
        };
        let holder_bound = holder.bind(py);
        let list = PyList::empty(py);
        for nid in ids {
            let proxy = DocHolderBase::proxy_for_id(holder_bound, nid.index())?;
            list.append(proxy)?;
        }
        Ok(list.unbind())
    }

    /// Native scalar & slice indexing (`el[i]`, `el[:]`, `el[a:b:c]`).
    fn __getitem__(&self, py: Python<'_>, index: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let (holder, id) = self.snapshot_holder_and_id(py);
        if let Ok(slice) = index.cast::<PySlice>() {
            let ids = {
                let guard = holder.get().shared.read_gil(py)?;
                let mut ids = Vec::new();
                guard.doc().content_children_ids(id, &mut ids);
                ids
            };
            let indices = slice.indices(ids.len() as isize)?;
            let holder_bound = holder.bind(py);
            let list = PyList::empty(py);
            let mut i = indices.start;
            for _ in 0..indices.slicelength {
                let proxy = DocHolderBase::proxy_for_id(holder_bound, ids[i as usize].index())?;
                list.append(proxy)?;
                i += indices.step;
            }
            return Ok(list.unbind().into_any());
        }
        let idx: isize = index.extract()?;
        let found = {
            let guard = holder.get().shared.read_gil(py)?;
            let doc = guard.doc();
            if idx >= 0 {
                let mut rem = idx as usize;
                let mut cur = doc.first_content_child(id);
                while let Some(c) = cur {
                    if rem == 0 {
                        break;
                    }
                    rem -= 1;
                    cur = doc.next_content_sibling(c);
                }
                cur
            } else {
                let mut ids = Vec::new();
                doc.content_children_ids(id, &mut ids);
                let pos = ids.len() as isize + idx;
                if pos >= 0 && (pos as usize) < ids.len() {
                    Some(ids[pos as usize])
                } else {
                    None
                }
            }
        };
        match found {
            Some(cid) => DocHolderBase::proxy_for_id(holder.bind(py), cid.index()),
            None => Err(PyIndexError::new_err("list index out of range")),
        }
    }

    fn __contains__(&self, py: Python<'_>, element: Bound<'_, PyAny>) -> PyResult<bool> {
        let Ok(other) = element.cast::<ElementBase>() else {
            return Ok(false);
        };
        let (self_holder, self_id) = self.snapshot_holder_and_id(py);
        let (other_holder, other_id) = other.get().snapshot_holder_and_id(py);
        if self_holder.as_ptr() != other_holder.as_ptr() {
            return Ok(false);
        }
        let guard = self_holder.get().shared.read_gil(py)?;
        Ok(guard.doc().parent(other_id) == Some(self_id))
    }

    /// Native `__copy__` / `__deepcopy__`: O(1) Copy-on-Write for standalone
    /// compact roots, flat compact subtree clone otherwise!
    fn __copy__(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.clone_standalone(py)
    }

    #[pyo3(signature = (_memo=None))]
    fn __deepcopy__(&self, py: Python<'_>, _memo: Option<Bound<'_, PyAny>>) -> PyResult<Py<PyAny>> {
        self.clone_standalone(py)
    }

    /// Native `append(element)`: compact-to-compact flat copy for cross-document
    /// moves + O(1) `repoint_subtree` + skips dead-holder detach on COW temp clones!
    fn append(&self, py: Python<'_>, element: Bound<'_, PyAny>) -> PyResult<()> {
        let Ok(src_el) = element.cast::<ElementBase>() else {
            let tname = element.get_type().name()?;
            return Err(PyTypeError::new_err(format!(
                "Argument must be an Element, got {}",
                tname
            )));
        };
        let src_ref = src_el.get();
        let dst_holder = self.holder_py().clone_ref(py);
        let dst_id = NodeId::new(self.node_id.get());
        let src_holder = src_ref.holder_py().clone_ref(py);
        let src_id = NodeId::new(src_ref.node_id.get());
        let src_ptr = src_ref.self_ptr.get();

        // Same-document move.
        if dst_holder.as_ptr() == src_holder.as_ptr() {
            let mut guard = dst_holder.get().shared.write_gil(py)?;
            guard.with_doc_mut(|_input, doc| {
                let mut tail = Vec::new();
                let mut sib = doc.next_sibling(src_id);
                while let Some(sid) = sib {
                    if matches!(
                        doc.node_kind_tag_of(sid),
                        Some(NodeKindTag::Text | NodeKindTag::CData)
                    ) {
                        tail.push(sid);
                        sib = doc.next_sibling(sid);
                    } else {
                        break;
                    }
                }
                if doc.parent(src_id).is_some() {
                    for &tid in &tail {
                        doc.detach(tid);
                    }
                    doc.detach(src_id);
                }
                doc.append_child(dst_id, src_id);
                let mut ref_id = src_id;
                for tid in tail {
                    doc.insert_after(dst_id, tid, ref_id);
                    ref_id = tid;
                }
            });
            return Ok(());
        }

        // Cross-document move: compact-to-compact import + append in one pass!
        let src_shared = Arc::clone(&src_holder.get().shared);
        let dst_shared = Arc::clone(&dst_holder.get().shared);

        let (new_id, had_parent, src_tail_ids) = {
            let (src_guard, mut dst_guard) =
                lock_src_read_dst_write_gil(py, &src_shared, &dst_shared)?;
            let sdoc = src_guard.doc();
            let had_parent = sdoc.parent(src_id).is_some();
            let mut tail_ids = Vec::new();
            let mut sib = sdoc.next_sibling(src_id);
            while let Some(sid) = sib {
                if matches!(
                    sdoc.node_kind_tag_of(sid),
                    Some(NodeKindTag::Text | NodeKindTag::CData)
                ) {
                    tail_ids.push(sid);
                    sib = sdoc.next_sibling(sid);
                } else {
                    break;
                }
            }
            let new_id = dst_guard
                .with_doc_mut(|_input, ddoc| {
                    let nid = ddoc.import_subtree_with_ns(sdoc, src_id, true, Some(dst_id))?;
                    let mut ref_id = nid;
                    for &tid in &tail_ids {
                        if let Some(ntid) = ddoc.import_subtree(sdoc, tid) {
                            ddoc.insert_after(dst_id, ntid, ref_id);
                            ref_id = ntid;
                        }
                    }
                    Some(nid)
                })
                .ok_or_else(|| {
                    PyValueError::new_err(
                        "cannot import this node (document root or attribute node)",
                    )
                })?;
            (new_id, had_parent, tail_ids)
        };

        // O(1) repoint fast path when `src_el` is the ONLY live proxy in `src_holder`
        // (ALWAYS true for `agg.append(copy.deepcopy(e))`!).
        let did_fast_repoint = unsafe {
            let src_st = &mut *src_holder.get().state.get();
            if src_st.live_count == 1
                && src_st.proxies.get(src_id.index()).copied() == Some(src_ptr)
            {
                src_st.proxies[src_id.index()] = std::ptr::null_mut();
                src_st.live_count = 0;
                true
            } else {
                false
            }
        };
        if did_fast_repoint {
            unsafe {
                src_ref.set_holder_py(dst_holder.clone_ref(py));
            }
            src_ref.node_id.set(new_id.index());
            unsafe {
                (*dst_holder.get().state.get()).insert_proxy_ptr(new_id.index(), src_ptr);
            }
        } else {
            DocHolderBase::repoint_subtree_ids(
                src_holder.bind(py),
                dst_holder.bind(py),
                src_id,
                new_id,
            )?;
        }

        // Only detach from `src_shared` if `src_id` had a parent AND someone
        // else still holds a reference to `src_holder` or `src_holder.doc`.
        // For `agg.append(copy.deepcopy(e))`, `src_holder` has refcnt == 1 and
        // is dropped immediately, so skipping detach avoids triggering COW!
        if had_parent {
            let holder_dying = did_fast_repoint
                && unsafe {
                    pyo3::ffi::Py_REFCNT(src_holder.as_ptr()) == 1
                        && pyo3::ffi::Py_REFCNT(src_holder.get().doc.as_ptr()) == 1
                };
            if !holder_dying {
                let mut src_guard = src_shared.write_gil(py)?;
                src_guard.with_doc_mut(|_input, sdoc| {
                    for tid in src_tail_ids {
                        sdoc.detach(tid);
                    }
                    sdoc.detach(src_id);
                });
            }
        }
        Ok(())
    }

    fn extend(&self, py: Python<'_>, elements: Bound<'_, PyAny>) -> PyResult<()> {
        for item in elements.try_iter()? {
            self.append(py, item?)?;
        }
        Ok(())
    }

    /// Clone and append every element in `elements` directly into this
    /// element's document in a single GIL-released pass, without mutating or
    /// detaching the source elements and without allocating intermediate
    /// per-element documents (replaces `t.extend(copy.deepcopy(e) for e in xs)`).
    fn extend_copies(&self, py: Python<'_>, elements: Bound<'_, PyAny>) -> PyResult<()> {
        // Materialize and retain all source proxies before snapshotting holders
        // and NodeIds: a generator argument may mutate/move `self` or earlier
        // yielded elements during iteration.
        let mut src_els: Vec<Py<ElementBase>> = Vec::new();
        for item in elements.try_iter()? {
            let obj = item?;
            let src_el = match obj.cast_into::<ElementBase>() {
                Ok(el) => el,
                Err(err) => {
                    let tname = err.into_inner().get_type().name()?;
                    return Err(PyTypeError::new_err(format!(
                        "Argument must be an Element, got {}",
                        tname
                    )));
                }
            };
            src_els.push(src_el.unbind());
        }
        if src_els.is_empty() {
            return Ok(());
        }

        // Snapshot destination and every source after Python iteration completes.
        let dst_holder = self.holder_py().clone_ref(py);
        let dst_id = NodeId::new(self.node_id.get());
        let dst_shared = Arc::clone(&dst_holder.get().shared);

        let mut items: Vec<(Arc<DocLock<OwnedDoc>>, NodeId)> = Vec::with_capacity(src_els.len());
        for src_el in &src_els {
            let src_ref = src_el.get();
            let src_holder = src_ref.holder_py();
            let src_id = NodeId::new(src_ref.node_id.get());
            items.push((Arc::clone(&src_holder.get().shared), src_id));
        }

        let any_same = items.iter().any(|(s, _)| Arc::ptr_eq(s, &dst_shared));
        if any_same {
            for (src_shared, src_id) in items {
                if Arc::ptr_eq(&src_shared, &dst_shared) {
                    let mut tmp = UDocument::new();
                    let (tmp_root, tmp_tails) = {
                        let g = dst_shared.read_gil(py)?;
                        let sdoc = g.doc();
                        let rid = tmp
                            .import_subtree_with_ns(sdoc, src_id, true, None)
                            .ok_or_else(|| PyValueError::new_err("cannot copy this node"))?;
                        tmp.append_child(tmp.root(), rid);
                        let mut tails: Vec<NodeId> = Vec::new();
                        let mut sib = sdoc.next_sibling(src_id);
                        while let Some(sid) = sib {
                            if matches!(
                                sdoc.node_kind_tag_of(sid),
                                Some(NodeKindTag::Text | NodeKindTag::CData)
                            ) {
                                if let Some(tid) =
                                    tmp.import_subtree_with_ns(sdoc, sid, false, None)
                                {
                                    tmp.append_child(tmp.root(), tid);
                                    tails.push(tid);
                                }
                                sib = sdoc.next_sibling(sid);
                            } else {
                                break;
                            }
                        }
                        (rid, tails)
                    };
                    let mut dst_guard = dst_shared.write_gil(py)?;
                    dst_guard
                        .with_doc_mut(|_input, ddoc| {
                            let new_id =
                                ddoc.import_subtree_with_ns(&tmp, tmp_root, true, Some(dst_id))?;
                            for tid in tmp_tails {
                                ddoc.import_subtree_with_ns(&tmp, tid, false, Some(dst_id))?;
                            }
                            Some(new_id)
                        })
                        .ok_or_else(|| PyValueError::new_err("cannot copy this node"))?;
                } else {
                    let (src_guard, mut dst_guard) =
                        lock_src_read_dst_write_gil(py, &src_shared, &dst_shared)?;
                    let sdoc = src_guard.doc();
                    dst_guard
                        .with_doc_mut(|_input, ddoc| {
                            let new_id =
                                ddoc.import_subtree_with_ns(sdoc, src_id, true, Some(dst_id))?;
                            let mut sib = sdoc.next_sibling(src_id);
                            while let Some(sid) = sib {
                                if matches!(
                                    sdoc.node_kind_tag_of(sid),
                                    Some(NodeKindTag::Text | NodeKindTag::CData)
                                ) {
                                    ddoc.import_subtree_with_ns(sdoc, sid, false, Some(dst_id))?;
                                    sib = sdoc.next_sibling(sid);
                                } else {
                                    break;
                                }
                            }
                            Some(new_id)
                        })
                        .ok_or_else(|| PyValueError::new_err("cannot copy this node"))?;
                }
            }
            return Ok(());
        }

        // Deduplicate source documents by lock address and partition them around
        // `dst_addr` so every lock is acquired once in canonical ascending
        // address order before any mutation of `dst`.
        let dst_addr = Arc::as_ptr(&dst_shared) as usize;
        let mut src_index_by_addr: std::collections::HashMap<usize, usize> =
            std::collections::HashMap::new();
        let mut unique_srcs: Vec<(usize, Arc<DocLock<OwnedDoc>>)> = Vec::new();
        let mut raw_items: Vec<(usize, NodeId)> = Vec::with_capacity(items.len());
        for (src_shared, src_id) in items {
            let addr = Arc::as_ptr(&src_shared) as usize;
            let idx = *src_index_by_addr.entry(addr).or_insert_with(|| {
                let next = unique_srcs.len();
                unique_srcs.push((addr, src_shared));
                next
            });
            raw_items.push((idx, src_id));
        }

        // Sort unique sources in canonical ascending lock-address order, split
        // into those below `dst_addr` and those above `dst_addr`.
        let mut order: Vec<usize> = (0..unique_srcs.len()).collect();
        order.sort_unstable_by_key(|&i| unique_srcs[i].0);
        let mut remap = vec![0usize; unique_srcs.len()];
        let mut before_detached: Vec<DetachedDoc<OwnedDoc>> = Vec::new();
        let mut after_detached: Vec<DetachedDoc<OwnedDoc>> = Vec::new();
        for (sorted_pos, &orig_idx) in order.iter().enumerate() {
            remap[orig_idx] = sorted_pos;
            let (addr, ref arc) = unique_srcs[orig_idx];
            let tok = DocLock::enter_detached(arc, py)?;
            if addr < dst_addr {
                before_detached.push(tok);
            } else {
                after_detached.push(tok);
            }
        }
        let dst_detached = DocLock::enter_detached(&dst_shared, py)?;
        let indexed_items: Vec<(usize, NodeId)> = raw_items
            .into_iter()
            .map(|(orig_idx, src_id)| (remap[orig_idx], src_id))
            .collect();

        enum ExtendCopyErr {
            Lock(&'static str),
            InvalidNode,
        }

        py.detach(move || -> Result<(), ExtendCopyErr> {
            let before_len = before_detached.len();
            let mut before_guards = Vec::with_capacity(before_len);
            for tok in &before_detached {
                before_guards.push(tok.try_read().map_err(ExtendCopyErr::Lock)?);
            }
            let mut dst_guard = dst_detached.try_write().map_err(ExtendCopyErr::Lock)?;
            let mut after_guards = Vec::with_capacity(after_detached.len());
            for tok in &after_detached {
                after_guards.push(tok.try_read().map_err(ExtendCopyErr::Lock)?);
            }

            let src_doc = |sorted_idx: usize| -> &UDocument<'_> {
                if sorted_idx < before_len {
                    before_guards[sorted_idx].doc()
                } else {
                    after_guards[sorted_idx - before_len].doc()
                }
            };

            let res = dst_guard.with_doc_mut(|_input, ddoc| -> Result<(), ExtendCopyErr> {
                // Pre-reserve destination compact arena across all sources once
                // so large aggregates (e.g. 10k+ SAML entities) avoid repeated
                // 100 MB vector reallocations.
                let (mut nodes, mut attrs, mut ns_decls, mut ns_ranges, mut owned_bytes) =
                    (0usize, 0usize, 0usize, 0usize, 0usize);
                for &(src_idx, src_id) in &indexed_items {
                    let sdoc = src_doc(src_idx);
                    if let Some((n, a, nd, nr, ob)) = sdoc.compact_import_size_hint(src_id) {
                        nodes = nodes.saturating_add(n);
                        attrs = attrs.saturating_add(a);
                        ns_decls = ns_decls.saturating_add(nd);
                        ns_ranges = ns_ranges.saturating_add(nr);
                        owned_bytes = owned_bytes.saturating_add(ob);
                    }
                    let mut sib = sdoc.next_sibling(src_id);
                    while let Some(sid) = sib {
                        if matches!(
                            sdoc.node_kind_tag_of(sid),
                            Some(NodeKindTag::Text | NodeKindTag::CData)
                        ) {
                            if let Some((n, a, nd, nr, ob)) = sdoc.compact_import_size_hint(sid) {
                                nodes = nodes.saturating_add(n);
                                attrs = attrs.saturating_add(a);
                                ns_decls = ns_decls.saturating_add(nd);
                                ns_ranges = ns_ranges.saturating_add(nr);
                                owned_bytes = owned_bytes.saturating_add(ob);
                            }
                            sib = sdoc.next_sibling(sid);
                        } else {
                            break;
                        }
                    }
                }
                ddoc.reserve_for_compact_imports(nodes, attrs, ns_decls, ns_ranges, owned_bytes);

                let mut cache = uppsala::CompactImportCache::new();
                for &(src_idx, src_id) in &indexed_items {
                    let sdoc = src_doc(src_idx);
                    ddoc.import_subtree_with_ns_cached(
                        sdoc,
                        src_id,
                        true,
                        Some(dst_id),
                        &mut cache,
                    )
                    .ok_or(ExtendCopyErr::InvalidNode)?;
                    let mut sib = sdoc.next_sibling(src_id);
                    while let Some(sid) = sib {
                        if matches!(
                            sdoc.node_kind_tag_of(sid),
                            Some(NodeKindTag::Text | NodeKindTag::CData)
                        ) {
                            ddoc.import_subtree_with_ns_cached(
                                sdoc,
                                sid,
                                false,
                                Some(dst_id),
                                &mut cache,
                            )
                            .ok_or(ExtendCopyErr::InvalidNode)?;
                            sib = sdoc.next_sibling(sid);
                        } else {
                            break;
                        }
                    }
                }
                Ok(())
            });

            // Drop guards in LIFO order so HELD_ATOMIC_LOCKS pops in O(1).
            while let Some(g) = after_guards.pop() {
                drop(g);
            }
            drop(dst_guard);
            while let Some(g) = before_guards.pop() {
                drop(g);
            }
            res
        })
        .map_err(|err| match err {
            ExtendCopyErr::Lock(msg) => lock_err_to_pyerr(msg),
            ExtendCopyErr::InvalidNode => PyValueError::new_err("cannot copy this node"),
        })?;
        Ok(())
    }

    /// Find all elements matching Clark `tag` in `self`'s subtree (without
    /// descending into matched elements — matching SAML `iter_entities`) and
    /// return each one as an independent standalone `_Element` copy. Clones
    /// large batches in parallel with the GIL released.
    fn clone_matching_elements(
        &self,
        py: Python<'_>,
        tag: Bound<'_, PyAny>,
    ) -> PyResult<Vec<Py<PyAny>>> {
        let (want_ns, want_local) = split_etree_key_py(&tag)?;
        let shared = self.shared_doc();
        let start = NodeId::new(self.node_id.get());
        let detached = DocLock::enter_detached(&shared, py)?;

        let cloned: Vec<(UDocument<'static>, usize)> = py
            .detach(
                move || -> Result<Vec<(UDocument<'static>, usize)>, String> {
                    let guard = detached.try_read().map_err(str::to_owned)?;
                    let doc = guard.doc();
                    let mut matches: Vec<NodeId> = Vec::new();
                    let mut stack: Vec<NodeId> = vec![start];
                    while let Some(nid) = stack.pop() {
                        if let Some((ns, _pfx, local)) = doc.element_qname_parts(nid) {
                            if local == want_local && ns == want_ns.as_deref() {
                                matches.push(nid);
                                continue;
                            }
                            // Push children in reverse so pre-order is preserved.
                            let mut cur = doc.last_child(nid);
                            while let Some(cid) = cur {
                                if doc.node_kind_tag_of(cid) == Some(NodeKindTag::Element) {
                                    stack.push(cid);
                                }
                                cur = doc.previous_sibling(cid);
                            }
                        }
                    }
                    if matches.is_empty() {
                        return Ok(Vec::new());
                    }
                    let num_threads = std::thread::available_parallelism()
                        .map(|p| p.get())
                        .unwrap_or(1)
                        .clamp(1, 4);
                    if matches.len() >= 32 && num_threads > 1 {
                        let chunk_size = matches.len().div_ceil(num_threads);
                        let chunks: Result<Vec<Vec<(UDocument<'static>, usize)>>, String> =
                            std::thread::scope(|s| {
                                let mut handles = Vec::with_capacity(num_threads);
                                for chunk in matches.chunks(chunk_size) {
                                    handles.push(s.spawn(move || {
                                        let mut local_out = Vec::with_capacity(chunk.len());
                                        for &nid in chunk {
                                            let (cdoc, new_id) = doc
                                                .clone_subtree_as_document(nid, true)
                                                .ok_or_else(|| {
                                                    "cannot clone element".to_string()
                                                })?;
                                            local_out.push((cdoc, new_id.index()));
                                        }
                                        Ok::<_, String>(local_out)
                                    }));
                                }
                                let mut all = Vec::with_capacity(handles.len());
                                for h in handles {
                                    all.push(
                                        h.join()
                                            .map_err(|_| "clone worker panicked".to_string())??,
                                    );
                                }
                                Ok(all)
                            });
                        let mut out = Vec::with_capacity(matches.len());
                        for part in chunks? {
                            out.extend(part);
                        }
                        Ok(out)
                    } else {
                        let mut out = Vec::with_capacity(matches.len());
                        for nid in matches {
                            let (cdoc, new_id) = doc
                                .clone_subtree_as_document(nid, true)
                                .ok_or_else(|| "cannot clone element".to_string())?;
                            out.push((cdoc, new_id.index()));
                        }
                        Ok(out)
                    }
                },
            )
            .map_err(PyRuntimeError::new_err)?;

        let mut result = Vec::with_capacity(cloned.len());
        for (cdoc, new_nid) in cloned {
            let shared = Arc::new(DocLock::new(OwnedDoc::from_owned(cdoc)));
            let doc_py = Py::new(
                py,
                Document {
                    inner: Arc::clone(&shared),
                },
            )?;
            let new_holder = Bound::new(py, DocHolderBase::from_parts(py, doc_py, shared))?;
            result.push(DocHolderBase::proxy_for_id(&new_holder, new_nid)?);
        }
        Ok(result)
    }

    /// Single-pass zero-materialization check returning `True` if any node in
    /// `self`'s subtree matches:
    /// - an element whose Clark tag is in `tags`, OR
    /// - an element carrying an attribute whose Clark name is in `attrs`, OR
    /// - an element whose Clark tag is in `nonempty_tags` whose first direct
    ///   text/CDATA node child is missing or whitespace-only, OR
    /// - a processing-instruction node when `match_pi` is `True`.
    fn fast_has_any_match(
        &self,
        py: Python<'_>,
        tags: Vec<Bound<'_, PyAny>>,
        attrs: Vec<Bound<'_, PyAny>>,
        nonempty_tags: Vec<Bound<'_, PyAny>>,
        match_pi: bool,
    ) -> PyResult<bool> {
        let want_tags: Vec<(Option<String>, String)> = tags
            .iter()
            .map(split_etree_key_py)
            .collect::<PyResult<_>>()?;
        let want_attrs: Vec<(Option<String>, String)> = attrs
            .iter()
            .map(split_etree_key_py)
            .collect::<PyResult<_>>()?;
        let want_nonempty: Vec<(Option<String>, String)> = nonempty_tags
            .iter()
            .map(split_etree_key_py)
            .collect::<PyResult<_>>()?;
        let shared = self.shared_doc();
        let start = NodeId::new(self.node_id.get());
        let detached = DocLock::enter_detached(&shared, py)?;
        py.detach(move || {
            let guard = detached.try_read()?;
            let doc = guard.doc();
            let mut stack: Vec<NodeId> = vec![start];
            while let Some(nid) = stack.pop() {
                match doc.node_kind_tag_of(nid) {
                    Some(NodeKindTag::ProcessingInstruction) => {
                        if match_pi {
                            return Ok(true);
                        }
                    }
                    Some(NodeKindTag::Element) => {
                        if let Some((ns, _pfx, local)) = doc.element_qname_parts(nid) {
                            if want_tags
                                .iter()
                                .any(|(wn, wl)| wl == local && wn.as_deref() == ns)
                            {
                                return Ok(true);
                            }
                            if !want_nonempty.is_empty()
                                && want_nonempty
                                    .iter()
                                    .any(|(wn, wl)| wl == local && wn.as_deref() == ns)
                            {
                                let mut first_text_empty = true;
                                for cid in doc.children_iter(nid) {
                                    if matches!(
                                        doc.node_kind_tag_of(cid),
                                        Some(NodeKindTag::Text | NodeKindTag::CData)
                                    ) {
                                        first_text_empty = doc
                                            .text_content(cid)
                                            .map_or(true, |s| s.trim().is_empty());
                                        break;
                                    }
                                }
                                if first_text_empty {
                                    return Ok(true);
                                }
                            }
                            if !want_attrs.is_empty() && doc.has_attributes(nid) {
                                let mut matched_attr = false;
                                doc.for_each_attribute_full(nid, |a_ns, _a_pfx, a_local, _val| {
                                    if !matched_attr
                                        && want_attrs
                                            .iter()
                                            .any(|(wn, wl)| wl == a_local && wn.as_deref() == a_ns)
                                    {
                                        matched_attr = true;
                                    }
                                });
                                if matched_attr {
                                    return Ok(true);
                                }
                            }
                        }
                        for cid in doc.children_iter(nid) {
                            match doc.node_kind_tag_of(cid) {
                                Some(NodeKindTag::Element) => stack.push(cid),
                                Some(NodeKindTag::ProcessingInstruction) if match_pi => {
                                    return Ok(true);
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(false)
        })
        .map_err(lock_err_to_pyerr)
    }

    /// Return all distinct namespace declaration URIs in scope on this element
    /// or declared on any descendant element, in a single zero-proxy Rust walk.
    fn all_namespace_uris(&self, py: Python<'_>) -> PyResult<Vec<String>> {
        let (holder, root_id) = self.snapshot_holder_and_id(py);
        let detached = DocLock::enter_detached(&holder.get().shared, py)?;
        let uris = py
            .detach(move || -> Result<Vec<String>, &'static str> {
                let guard = detached.try_read()?;
                let doc = guard.doc();
                let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
                let mut out: Vec<String> = Vec::new();
                // Effective ancestor bindings in scope on root_id (innermost wins).
                let mut bound_prefixes: std::collections::HashSet<String> =
                    std::collections::HashSet::new();
                let mut cur = Some(root_id);
                while let Some(anc) = cur {
                    if doc.node_kind_tag_of(anc) == Some(NodeKindTag::Element) {
                        doc.for_each_ns_decl(anc, |p, u| {
                            if !bound_prefixes.contains(p) {
                                bound_prefixes.insert(p.to_string());
                                if !u.is_empty() && !seen.contains(u) {
                                    seen.insert(u.to_string());
                                    out.push(u.to_string());
                                }
                            }
                        });
                        cur = doc.parent(anc);
                    } else {
                        break;
                    }
                }
                // Iterative DFS over descendants of root_id.
                let mut stack: Vec<NodeId> = doc
                    .children_iter(root_id)
                    .filter(|&c| doc.node_kind_tag_of(c) == Some(NodeKindTag::Element))
                    .collect();
                while let Some(id) = stack.pop() {
                    doc.for_each_ns_decl(id, |_p, u| {
                        if !u.is_empty() && !seen.contains(u) {
                            seen.insert(u.to_string());
                            out.push(u.to_string());
                        }
                    });
                    for child in doc.children_iter(id) {
                        if doc.node_kind_tag_of(child) == Some(NodeKindTag::Element) {
                            stack.push(child);
                        }
                    }
                }
                Ok(out)
            })
            .map_err(lock_err_to_pyerr)?;
        Ok(uris)
    }

    /// Fast native `find` for common ElementPath queries, falling back to ElementPath.
    #[pyo3(signature = (path, namespaces=None))]
    fn find(
        slf: &Bound<'_, Self>,
        py: Python<'_>,
        path: &str,
        namespaces: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        if namespaces.is_none() {
            if let Some(fp) = parse_fast_element_path(path) {
                let cell = slf.get();
                let (holder, id) = cell.snapshot_holder_and_id(py);
                let found = {
                    let guard = holder.get().shared.read_gil(py)?;
                    let mut out = Vec::with_capacity(1);
                    guard.doc().find_elements_by_tag_and_attr(
                        id,
                        fp.descendants,
                        fp.tag_wildcard,
                        fp.tag_ns,
                        fp.tag_local,
                        fp.attr,
                        1,
                        &mut out,
                    );
                    out.into_iter().next()
                };
                return match found {
                    Some(nid) => DocHolderBase::proxy_for_id(holder.bind(py), nid.index()),
                    None => Ok(py.None()),
                };
            }
        }
        let cb = &cold_methods(py)?.find;
        cb.call1(py, (slf, path, namespaces))
    }

    /// Fast native `findall` for common ElementPath queries (zero proxies for non-matches!).
    #[pyo3(signature = (path, namespaces=None))]
    fn findall(
        slf: &Bound<'_, Self>,
        py: Python<'_>,
        path: &str,
        namespaces: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        if namespaces.is_none() {
            if let Some(fp) = parse_fast_element_path(path) {
                let cell = slf.get();
                let (holder, id) = cell.snapshot_holder_and_id(py);
                let ids = {
                    let guard = holder.get().shared.read_gil(py)?;
                    let mut out = Vec::new();
                    guard.doc().find_elements_by_tag_and_attr(
                        id,
                        fp.descendants,
                        fp.tag_wildcard,
                        fp.tag_ns,
                        fp.tag_local,
                        fp.attr,
                        usize::MAX,
                        &mut out,
                    );
                    out
                };
                let holder_bound = holder.bind(py);
                let list = PyList::empty(py);
                for nid in ids {
                    list.append(DocHolderBase::proxy_for_id(holder_bound, nid.index())?)?;
                }
                return Ok(list.unbind().into_any());
            }
        }
        let cb = &cold_methods(py)?.findall;
        cb.call1(py, (slf, path, namespaces))
    }

    /// Return the text of the first matching subelement, or `default` if none matches.
    #[pyo3(signature = (path, default=None, namespaces=None))]
    fn findtext(
        slf: &Bound<'_, Self>,
        py: Python<'_>,
        path: &str,
        default: Option<Py<PyAny>>,
        namespaces: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        if namespaces.is_none() {
            if let Some(fp) = parse_fast_element_path(path) {
                let cell = slf.get();
                let (holder, id) = cell.snapshot_holder_and_id(py);
                let guard = holder.get().shared.read_gil(py)?;
                let doc = guard.doc();
                let mut out = Vec::with_capacity(1);
                doc.find_elements_by_tag_and_attr(
                    id,
                    fp.descendants,
                    fp.tag_wildcard,
                    fp.tag_ns,
                    fp.tag_local,
                    fp.attr,
                    1,
                    &mut out,
                );
                return match out.into_iter().next() {
                    Some(nid) => match leading_text_run_detached(doc, nid) {
                        Some(s) => Ok(PyString::new(py, &s).into_any().unbind()),
                        None => Ok(PyString::new(py, "").into_any().unbind()),
                    },
                    None => Ok(default.unwrap_or_else(|| py.None())),
                };
            }
        }
        let cb = &cold_methods(py)?.findtext;
        cb.call1(py, (slf, path, default, namespaces))
    }

    /// Iterate over all matching subelements in document order.
    #[pyo3(signature = (path, namespaces=None))]
    fn iterfind(
        slf: &Bound<'_, Self>,
        py: Python<'_>,
        path: &str,
        namespaces: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let cb = &cold_methods(py)?.iterfind;
        cb.call1(py, (slf, path, namespaces))
    }

    // -- Cold methods forwarded to registered Python helpers ---------------

    fn __repr__(slf: &Bound<'_, Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        cold_methods(py)?.repr.call1(py, (slf,))
    }

    /// Mutable mapping view over this element's attributes.
    #[getter(attrib)]
    fn get_attrib(slf: &Bound<'_, Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        cold_methods(py)?.attrib.call1(py, (slf,))
    }

    /// Set attribute `key` to `value` on this element.
    fn set(
        slf: &Bound<'_, Self>,
        py: Python<'_>,
        key: Bound<'_, PyAny>,
        value: Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        cold_methods(py)?.set.call1(py, (slf, key, value))
    }

    fn __setitem__(
        slf: &Bound<'_, Self>,
        py: Python<'_>,
        index: Bound<'_, PyAny>,
        element: Bound<'_, PyAny>,
    ) -> PyResult<()> {
        cold_methods(py)?.setitem.call1(py, (slf, index, element))?;
        Ok(())
    }

    fn __delitem__(slf: &Bound<'_, Self>, py: Python<'_>, index: Bound<'_, PyAny>) -> PyResult<()> {
        cold_methods(py)?.delitem.call1(py, (slf, index))?;
        Ok(())
    }

    /// Return the index of `child` among this element's content children.
    #[pyo3(signature = (child, start=None, stop=None))]
    fn index(
        slf: &Bound<'_, Self>,
        py: Python<'_>,
        child: Bound<'_, PyAny>,
        start: Option<Bound<'_, PyAny>>,
        stop: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        cold_methods(py)?.index.call1(py, (slf, child, start, stop))
    }

    /// Insert `element` at child position `index`.
    fn insert(
        slf: &Bound<'_, Self>,
        py: Python<'_>,
        index: Bound<'_, PyAny>,
        element: Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        cold_methods(py)?.insert.call1(py, (slf, index, element))
    }

    /// Remove `element` from this element's children.
    fn remove(
        slf: &Bound<'_, Self>,
        py: Python<'_>,
        element: Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        cold_methods(py)?.remove.call1(py, (slf, element))
    }

    /// Replace `old_element` with `new_element` among this element's children.
    fn replace(
        slf: &Bound<'_, Self>,
        py: Python<'_>,
        old_element: Bound<'_, PyAny>,
        new_element: Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        cold_methods(py)?
            .replace
            .call1(py, (slf, old_element, new_element))
    }

    /// Insert `element` immediately after this element in its parent.
    fn addnext(
        slf: &Bound<'_, Self>,
        py: Python<'_>,
        element: Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        cold_methods(py)?.addnext.call1(py, (slf, element))
    }

    /// Insert `element` immediately before this element in its parent.
    fn addprevious(
        slf: &Bound<'_, Self>,
        py: Python<'_>,
        element: Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        cold_methods(py)?.addprevious.call1(py, (slf, element))
    }

    /// Create a new standalone element with the given tag, attributes, and `nsmap`.
    #[pyo3(signature = (_tag, attrib=None, nsmap=None, **extra))]
    fn makeelement(
        slf: &Bound<'_, Self>,
        py: Python<'_>,
        _tag: Bound<'_, PyAny>,
        attrib: Option<Bound<'_, PyAny>>,
        nsmap: Option<Bound<'_, PyAny>>,
        extra: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        cold_methods(py)?
            .makeelement
            .call(py, (slf, _tag, attrib, nsmap), extra)
    }

    /// Iterate over following (or preceding) siblings matching `tag`.
    #[pyo3(signature = (tag=None, preceding=false))]
    fn itersiblings(
        slf: &Bound<'_, Self>,
        py: Python<'_>,
        tag: Option<Bound<'_, PyAny>>,
        preceding: bool,
    ) -> PyResult<Py<PyAny>> {
        cold_methods(py)?
            .itersiblings
            .call1(py, (slf, tag, preceding))
    }

    /// Iterate over ancestor elements matching `tag` from parent up to root.
    #[pyo3(signature = (tag=None))]
    fn iterancestors(
        slf: &Bound<'_, Self>,
        py: Python<'_>,
        tag: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        cold_methods(py)?.iterancestors.call1(py, (slf, tag))
    }

    /// Iterate over descendant elements (excluding self) matching `tag`.
    #[pyo3(signature = (tag=None))]
    fn iterdescendants(
        slf: &Bound<'_, Self>,
        py: Python<'_>,
        tag: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        cold_methods(py)?.iterdescendants.call1(py, (slf, tag))
    }

    /// Iterate over all text segments in this subtree in document order.
    fn itertext(slf: &Bound<'_, Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        cold_methods(py)?.itertext.call1(py, (slf,))
    }

    /// Return an `_ElementTree` wrapping the root of this element's document.
    fn getroottree(slf: &Bound<'_, Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        cold_methods(py)?.getroottree.call1(py, (slf,))
    }

    /// Process `xi:include` directives in this subtree.
    #[pyo3(signature = (*, network_access=false))]
    fn xinclude(
        slf: &Bound<'_, Self>,
        py: Python<'_>,
        network_access: bool,
    ) -> PyResult<Py<PyAny>> {
        let kw = PyDict::new(py);
        kw.set_item("network_access", network_access)?;
        cold_methods(py)?.xinclude.call(py, (slf,), Some(&kw))
    }

    /// Evaluate an XPath 1.0 expression relative to this element.
    #[pyo3(signature = (_path, namespaces=None, smart_strings=true, **variables))]
    fn xpath(
        slf: &Bound<'_, Self>,
        py: Python<'_>,
        _path: Bound<'_, PyAny>,
        namespaces: Option<Bound<'_, PyAny>>,
        smart_strings: bool,
        variables: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        cold_methods(py)?
            .xpath
            .call(py, (slf, _path, namespaces, smart_strings), variables)
    }
}

impl ElementBase {
    /// Clone this element's subtree into a standalone document:
    /// - O(1) Copy-on-Write (`Arc::clone(&guard.cell)`) when this element is
    ///   the sole child of a compact `Document` with no `doctype`, preserving
    ///   the source `mut_gen` so mutated clones do not expose stale source bytes.
    /// - Flat compact-to-compact subtree copy otherwise.
    fn clone_standalone(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let (holder, id) = self.snapshot_holder_and_id(py);
        let (owned, new_nid) = {
            let guard = holder.get().shared.read_gil(py)?;
            let doc = guard.doc();
            if doc.is_compact()
                && doc.doctype.is_none()
                && doc.document_element() == Some(id)
                && doc.first_child(doc.root()) == Some(id)
                && doc.last_child(doc.root()) == Some(id)
            {
                (
                    OwnedDoc {
                        cell: Arc::clone(&guard.cell),
                        mut_gen: guard.mut_gen,
                    },
                    id.index(),
                )
            } else {
                let (cloned_doc, new_id) =
                    doc.clone_subtree_as_document(id, true).ok_or_else(|| {
                        PyValueError::new_err(
                            "cannot clone this node (document root or attribute node)",
                        )
                    })?;
                (OwnedDoc::from_owned(cloned_doc), new_id.index())
            }
        };
        let shared = Arc::new(DocLock::new(owned));
        let doc_py = Py::new(
            py,
            Document {
                inner: Arc::clone(&shared),
            },
        )?;
        let new_holder = Bound::new(py, DocHolderBase::from_parts(py, doc_py, shared))?;
        DocHolderBase::proxy_for_id(&new_holder, new_nid)
    }
}

/// Fast FNV-1a style hash of `(ns_id, local_bytes)` for the open-addressed tag table.
#[inline(always)]
fn hash_tag_key(ns_id: u16, ns_len: usize, local: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ ((ns_id as u64) << 32) ^ (ns_len as u64);
    for &b in local {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

struct InternedTag {
    hash: u64,
    ns_id: u16,
    ns: Option<String>,
    local: String,
    object: Py<PyString>,
}

impl InternedTag {
    #[inline(always)]
    fn matches(&self, ns_id: u16, ns: Option<&str>, local: &str) -> bool {
        if self.local != local {
            return false;
        }
        if ns_id != u16::MAX && self.ns_id == ns_id {
            return true;
        }
        self.ns.as_deref() == ns
    }
}

struct HolderState {
    proxies: Vec<*mut pyo3::ffi::PyObject>,
    live_count: usize,
    tag_buckets: Vec<Option<InternedTag>>,
    tag_count: usize,
    ns_str_intern: Vec<(String, Py<PyString>)>,
    nsmap_cache_node: Option<usize>,
    nsmap_cache_gen: u64,
    nsmap_cache_dict: Option<Py<PyDict>>,
    ns_counter: usize,
    base_url: Py<PyAny>,
}

impl HolderState {
    #[inline]
    fn insert_proxy_ptr(&mut self, nid: usize, ptr: *mut pyo3::ffi::PyObject) {
        if nid >= self.proxies.len() {
            self.proxies.resize(nid + 1, std::ptr::null_mut());
        }
        if self.proxies[nid].is_null() {
            self.live_count += 1;
        }
        self.proxies[nid] = ptr;
    }

    #[inline]
    fn remove_proxy_ptr(&mut self, nid: usize) -> *mut pyo3::ffi::PyObject {
        let Some(slot) = self.proxies.get_mut(nid) else {
            return std::ptr::null_mut();
        };
        let old = *slot;
        if !old.is_null() {
            *slot = std::ptr::null_mut();
            self.live_count = self.live_count.saturating_sub(1);
        }
        old
    }

    #[inline(always)]
    fn lookup_tag_fast(
        &self,
        py: Python<'_>,
        ns_id: u16,
        ns: Option<&str>,
        local: &str,
    ) -> Option<Py<PyString>> {
        let cap = self.tag_buckets.len();
        if cap == 0 {
            return None;
        }
        let mask = cap - 1;
        let h = hash_tag_key(ns_id, ns.map_or(0, str::len), local.as_bytes());
        let mut idx = (h as usize) & mask;
        loop {
            let entry = self.tag_buckets[idx].as_ref()?;
            if entry.hash == h && entry.matches(ns_id, ns, local) {
                return Some(entry.object.clone_ref(py));
            }
            idx = (idx + 1) & mask;
        }
    }

    fn insert_tag_entry(&mut self, entry: InternedTag) {
        if self.tag_buckets.is_empty() || (self.tag_count + 1) * 2 > self.tag_buckets.len() {
            let new_cap = (self.tag_buckets.len() * 2).max(32);
            let mut new_buckets: Vec<Option<InternedTag>> = (0..new_cap).map(|_| None).collect();
            let mask = new_cap - 1;
            for old in self.tag_buckets.drain(..).flatten() {
                let mut idx = (old.hash as usize) & mask;
                while new_buckets[idx].is_some() {
                    idx = (idx + 1) & mask;
                }
                new_buckets[idx] = Some(old);
            }
            self.tag_buckets = new_buckets;
        }
        let mask = self.tag_buckets.len() - 1;
        let mut idx = (entry.hash as usize) & mask;
        while self.tag_buckets[idx].is_some() {
            idx = (idx + 1) & mask;
        }
        self.tag_buckets[idx] = Some(entry);
        self.tag_count += 1;
    }
}

/// Native frozen per-document holder owning the `Document`, raw-pointer identity
/// proxy cache, open-addressed tag intern table, and parent `nsmap` cache.
/// Marked `frozen` so `Py<DocHolderBase>::get()` reads `shared` and `state`
/// directly in 1 instruction with zero PyO3 `PyClassBorrowChecker` overhead.
#[pyclass(frozen, subclass, weakref, name = "_DocHolderBase")]
struct DocHolderBase {
    doc: Py<Document>,
    shared: SharedDoc,
    state: UnsafeCell<HolderState>,
}

// SAFETY: `state` is only ever accessed while holding the Python GIL.
unsafe impl Send for DocHolderBase {}
unsafe impl Sync for DocHolderBase {}

impl DocHolderBase {
    fn from_parts(py: Python<'_>, doc: Py<Document>, shared: SharedDoc) -> Self {
        DocHolderBase {
            doc,
            shared,
            state: UnsafeCell::new(HolderState {
                proxies: Vec::new(),
                live_count: 0,
                tag_buckets: Vec::new(),
                tag_count: 0,
                ns_str_intern: Vec::new(),
                nsmap_cache_node: None,
                nsmap_cache_gen: u64::MAX,
                nsmap_cache_dict: None,
                ns_counter: 0,
                base_url: py.None(),
            }),
        }
    }

    #[inline(always)]
    fn lookup_tag_fast(
        &self,
        py: Python<'_>,
        ns_id: u16,
        ns: Option<&str>,
        local: &str,
    ) -> Option<Py<PyString>> {
        unsafe { (*self.state.get()).lookup_tag_fast(py, ns_id, ns, local) }
    }

    fn intern_tag_fast(
        &self,
        py: Python<'_>,
        ns_id: u16,
        ns: Option<&str>,
        local: &str,
    ) -> PyResult<Py<PyString>> {
        if let Some(s) = self.lookup_tag_fast(py, ns_id, ns, local) {
            return Ok(s);
        }
        let clark = match ns {
            Some(ns) if !ns.is_empty() => format!("{{{}}}{}", ns, local),
            _ => local.to_string(),
        };
        let obj = PyString::new(py, &clark).unbind();
        let st = unsafe { &mut *self.state.get() };
        if let Some(s) = st.lookup_tag_fast(py, ns_id, ns, local) {
            return Ok(s);
        }
        let h = hash_tag_key(ns_id, ns.map_or(0, str::len), local.as_bytes());
        st.insert_tag_entry(InternedTag {
            hash: h,
            ns_id,
            ns: ns.map(str::to_owned),
            local: local.to_string(),
            object: obj.clone_ref(py),
        });
        Ok(obj)
    }

    fn intern_ns_str(&self, py: Python<'_>, s: &str) -> Py<PyString> {
        unsafe {
            let st = &*self.state.get();
            for (k, v) in &st.ns_str_intern {
                if k == s {
                    return v.clone_ref(py);
                }
            }
        }
        let obj = PyString::new(py, s).unbind();
        unsafe {
            let st = &mut *self.state.get();
            for (k, v) in &st.ns_str_intern {
                if k == s {
                    return v.clone_ref(py);
                }
            }
            st.ns_str_intern.push((s.to_string(), obj.clone_ref(py)));
        }
        obj
    }

    /// Return the identity-stable `_Element` for `nid`:
    /// - Cache HIT: raw pointer load + `Py_REFCNT > 0` + `Py_INCREF` (~4 ns, zero RefCell!).
    /// - Cache MISS: direct freelist `Bound::new(ElementBase)` (~20 ns, zero RefCell!).
    #[inline]
    fn proxy_for_id(slf: &Bound<'_, DocHolderBase>, nid: usize) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let h = slf.get();
        unsafe {
            let st = &*h.state.get();
            if let Some(&ptr) = st.proxies.get(nid) {
                if !ptr.is_null() && pyo3::ffi::Py_REFCNT(ptr) > 0 {
                    pyo3::ffi::Py_INCREF(ptr);
                    return Ok(Bound::from_owned_ptr(py, ptr).unbind());
                }
            }
        }
        let el = Bound::new(
            py,
            ElementBase {
                holder: UnsafeCell::new(slf.clone().unbind()),
                node_id: Cell::new(nid),
                self_ptr: Cell::new(std::ptr::null_mut()),
            },
        )?;
        let raw_ptr = el.as_ptr();
        el.get().self_ptr.set(raw_ptr);
        unsafe {
            (*h.state.get()).insert_proxy_ptr(nid, raw_ptr);
        }
        Ok(el.unbind().into_any())
    }

    fn repoint_subtree_ids(
        slf: &Bound<'_, DocHolderBase>,
        dst: &Bound<'_, DocHolderBase>,
        snode_id: NodeId,
        dnode_id: NodeId,
    ) -> PyResult<()> {
        let py = slf.py();
        if slf.is(dst) {
            return Ok(());
        }
        let src_h = slf.get();
        let dst_h = dst.get();
        let live = unsafe { (*src_h.state.get()).live_count };
        if live == 0 {
            return Ok(());
        }
        // Fast path: 1 live proxy and it's the moved root itself -> O(1), skip tree walk!
        if live == 1 {
            let root_ptr = unsafe {
                (&*src_h.state.get())
                    .proxies
                    .get(snode_id.index())
                    .copied()
                    .unwrap_or(std::ptr::null_mut())
            };
            if !root_ptr.is_null() && unsafe { pyo3::ffi::Py_REFCNT(root_ptr) > 0 } {
                unsafe { pyo3::ffi::Py_INCREF(root_ptr) };
                let el_any: Py<PyAny> = unsafe { Bound::from_owned_ptr(py, root_ptr).unbind() };
                unsafe { (*src_h.state.get()).remove_proxy_ptr(snode_id.index()) };
                let el_base = el_any.bind(py).cast::<ElementBase>()?;
                let el_ref = el_base.get();
                unsafe {
                    el_ref.set_holder_py(dst.clone().unbind());
                }
                el_ref.node_id.set(dnode_id.index());
                unsafe { (*dst_h.state.get()).insert_proxy_ptr(dnode_id.index(), root_ptr) };
                return Ok(());
            }
        }
        let pairs: Vec<(usize, usize)> = {
            let src_shared = Arc::clone(&src_h.shared);
            let dst_shared = Arc::clone(&dst_h.shared);
            let mut pairs = Vec::new();
            if Arc::ptr_eq(&src_shared, &dst_shared) {
                let guard = src_shared.read_gil(py)?;
                let doc = guard.doc();
                let mut stack = vec![(snode_id, dnode_id)];
                while let Some((s, d)) = stack.pop() {
                    pairs.push((s.index(), d.index()));
                    let mut sc = doc.first_child(s);
                    let mut dc = doc.first_child(d);
                    while let (Some(scn), Some(dcn)) = (sc, dc) {
                        stack.push((scn, dcn));
                        sc = doc.next_sibling(scn);
                        dc = doc.next_sibling(dcn);
                    }
                }
            } else {
                let (sg, dg) = lock_two_read_gil(py, &src_shared, &dst_shared)?;
                let sdoc = sg.doc();
                let ddoc = dg.doc();
                let mut stack = vec![(snode_id, dnode_id)];
                while let Some((s, d)) = stack.pop() {
                    pairs.push((s.index(), d.index()));
                    let mut sc = sdoc.first_child(s);
                    let mut dc = ddoc.first_child(d);
                    while let (Some(scn), Some(dcn)) = (sc, dc) {
                        stack.push((scn, dcn));
                        sc = sdoc.next_sibling(scn);
                        dc = ddoc.next_sibling(dcn);
                    }
                }
            }
            pairs
        };
        for (sid, did) in pairs {
            let ptr = unsafe { (*src_h.state.get()).remove_proxy_ptr(sid) };
            if ptr.is_null() || unsafe { pyo3::ffi::Py_REFCNT(ptr) <= 0 } {
                continue;
            }
            unsafe { pyo3::ffi::Py_INCREF(ptr) };
            let el_any: Py<PyAny> = unsafe { Bound::from_owned_ptr(py, ptr).unbind() };
            let el_base = el_any.bind(py).cast::<ElementBase>()?;
            let el_ref = el_base.get();
            unsafe {
                el_ref.set_holder_py(dst.clone().unbind());
            }
            el_ref.node_id.set(did);
            unsafe { (*dst_h.state.get()).insert_proxy_ptr(did, ptr) };
            if unsafe { (*src_h.state.get()).live_count } == 0 {
                break;
            }
        }
        Ok(())
    }
}

fn apply_own_ns_decls(
    py: Python<'_>,
    holder: &DocHolderBase,
    doc: &UDocument<'_>,
    id: NodeId,
    dict: &Bound<'_, PyDict>,
) -> PyResult<()> {
    let mut err: Option<PyErr> = None;
    doc.for_each_ns_decl(id, |p, u| {
        if err.is_some() {
            return;
        }
        let u_py = holder.intern_ns_str(py, u);
        let res = if p.is_empty() {
            dict.set_item(py.None(), u_py)
        } else {
            let p_py = holder.intern_ns_str(py, p);
            dict.set_item(p_py, u_py)
        };
        if let Err(e) = res {
            err = Some(e);
        }
    });
    match err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

fn build_nsmap_dict<'py>(
    py: Python<'py>,
    holder: &DocHolderBase,
    doc: &UDocument<'_>,
    id: NodeId,
) -> PyResult<Bound<'py, PyDict>> {
    let mut chain = Vec::new();
    let mut cur = Some(id);
    while let Some(nid) = cur {
        if doc.node_kind_tag_of(nid) == Some(NodeKindTag::Element) {
            chain.push(nid);
            cur = doc.parent(nid);
        } else {
            break;
        }
    }
    let d = PyDict::new(py);
    for &nid in chain.iter().rev() {
        if doc.has_own_ns_decls(nid) {
            apply_own_ns_decls(py, holder, doc, nid, &d)?;
        }
    }
    Ok(d)
}

#[pymethods]
impl DocHolderBase {
    #[new]
    fn new(py: Python<'_>, doc: Py<Document>) -> Self {
        let shared = Arc::clone(&doc.bind(py).borrow().inner);
        DocHolderBase::from_parts(py, doc, shared)
    }

    #[getter]
    fn doc(&self, py: Python<'_>) -> Py<Document> {
        self.doc.clone_ref(py)
    }

    #[getter(base_url)]
    fn get_base_url(&self, py: Python<'_>) -> Py<PyAny> {
        unsafe { (*self.state.get()).base_url.clone_ref(py) }
    }

    #[setter(base_url)]
    fn set_base_url(&self, value: Py<PyAny>) {
        unsafe {
            (*self.state.get()).base_url = value;
        }
    }

    #[getter(_ns_counter)]
    fn get_ns_counter(&self) -> usize {
        unsafe { (*self.state.get()).ns_counter }
    }

    #[setter(_ns_counter)]
    fn set_ns_counter(&self, value: usize) {
        unsafe {
            (*self.state.get()).ns_counter = value;
        }
    }

    /// Generate a fresh `ns<N>` prefix not already in scope on `node`.
    fn new_prefix(&self, py: Python<'_>, node: PyRef<'_, Node>) -> PyResult<String> {
        let mut in_scope: Vec<String> = Vec::new();
        {
            let guard = self.shared.read_gil(py)?;
            let doc = guard.doc();
            let mut cur = Some(node.id);
            while let Some(id) = cur {
                if doc.node_kind_tag_of(id) != Some(NodeKindTag::Element) {
                    break;
                }
                doc.for_each_ns_decl(id, |p, _| {
                    if !p.is_empty() {
                        in_scope.push(p.to_string());
                    }
                });
                cur = doc.parent(id);
            }
        }
        let st = unsafe { &mut *self.state.get() };
        loop {
            let pfx = format!("ns{}", st.ns_counter);
            st.ns_counter += 1;
            if !in_scope.iter().any(|s| s == &pfx) {
                return Ok(pfx);
            }
        }
    }

    fn proxy(slf: &Bound<'_, Self>, node: Option<Py<Node>>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let Some(node) = node else {
            return Ok(py.None());
        };
        let nid = node.bind(py).borrow().id.index();
        DocHolderBase::proxy_for_id(slf, nid)
    }

    fn repoint_subtree(
        slf: &Bound<'_, Self>,
        dst: &Bound<'_, DocHolderBase>,
        snode: PyRef<'_, Node>,
        dnode: PyRef<'_, Node>,
    ) -> PyResult<()> {
        DocHolderBase::repoint_subtree_ids(slf, dst, snode.id, dnode.id)
    }

    fn _proxy_cache_len(&self) -> usize {
        unsafe { (*self.state.get()).live_count }
    }
}

// ---------------------------------------------------------------------------
// NodeIterator
// ---------------------------------------------------------------------------

#[pyclass]
struct NodeIterator {
    doc: SharedDoc,
    ids: Vec<NodeId>,
    index: usize,
}

#[pymethods]
impl NodeIterator {
    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(&mut self) -> Option<Node> {
        if self.index < self.ids.len() {
            let id = self.ids[self.index];
            self.index += 1;
            Some(Node {
                doc: Arc::clone(&self.doc),
                id,
            })
        } else {
            None
        }
    }
}

// ---------------------------------------------------------------------------
// DescendantIterator
// ---------------------------------------------------------------------------

enum DescFilter {
    All,
    Elements,
    Named { ns: Option<String>, local: String },
}

impl DescFilter {
    fn parse(tag: Option<&str>) -> DescFilter {
        match tag {
            None => DescFilter::All,
            Some("*") => DescFilter::Elements,
            Some(t) => {
                if let Some(rest) = t.strip_prefix('{') {
                    if let Some(idx) = rest.find('}') {
                        let ns = &rest[..idx];
                        let local = &rest[idx + 1..];
                        return DescFilter::Named {
                            ns: if ns.is_empty() {
                                None
                            } else {
                                Some(ns.to_string())
                            },
                            local: local.to_string(),
                        };
                    }
                }
                DescFilter::Named {
                    ns: None,
                    local: t.to_string(),
                }
            }
        }
    }

    #[inline(always)]
    fn as_scan_args(&self) -> (u8, Option<&str>, &str) {
        match self {
            DescFilter::All => (0, None, ""),
            DescFilter::Elements => (1, None, ""),
            DescFilter::Named { ns, local } => (2, ns.as_deref(), local.as_str()),
        }
    }
}

/// Zero-alloc tag parser for `ElementBase::iter(tag)`: when `tag` is a Python
/// `str`, keeps a reference to `Py<PyString>` and records byte offsets instead
/// of heap-allocating `ns` and `local` Rust `String`s!
#[allow(clippy::type_complexity)]
fn parse_iter_tag(
    py: Python<'_>,
    tag: Option<&Bound<'_, PyAny>>,
) -> PyResult<(
    u8,
    Option<Py<PyString>>,
    usize,
    usize,
    Option<String>,
    String,
)> {
    let Some(tag) = tag else {
        return Ok((0, None, 0, 0, None, String::new()));
    };
    if tag.is_none() {
        return Ok((0, None, 0, 0, None, String::new()));
    }
    if let Ok(s_obj) = tag.cast::<PyString>() {
        let s = pystr_as_str(py, s_obj)?;
        if s == "*" {
            return Ok((1, None, 0, 0, None, String::new()));
        }
        if let Some(rest) = s.strip_prefix('{') {
            if let Some(idx) = rest.find('}') {
                // `ns` is `s[1..1+idx]` (empty if idx == 0 -> ns_end = 0),
                // `local` is `s[idx+2..]`.
                let ns_end = if idx == 0 { 0 } else { 1 + idx };
                return Ok((
                    2,
                    Some(s_obj.clone().unbind()),
                    ns_end,
                    idx + 2,
                    None,
                    String::new(),
                ));
            }
        }
        return Ok((2, Some(s_obj.clone().unbind()), 0, 0, None, String::new()));
    }
    // QName-like object with `.text` attribute.
    match tag.getattr("text") {
        Ok(text) => {
            if let Ok(s_obj) = text.cast::<PyString>() {
                let s = pystr_as_str(py, s_obj)?;
                if s == "*" {
                    return Ok((1, None, 0, 0, None, String::new()));
                }
                if let Some(rest) = s.strip_prefix('{') {
                    if let Some(idx) = rest.find('}') {
                        let ns_end = if idx == 0 { 0 } else { 1 + idx };
                        return Ok((
                            2,
                            Some(s_obj.clone().unbind()),
                            ns_end,
                            idx + 2,
                            None,
                            String::new(),
                        ));
                    }
                }
                return Ok((2, Some(s_obj.clone().unbind()), 0, 0, None, String::new()));
            }
        }
        Err(err) if err.is_instance_of::<PyAttributeError>(py) => {}
        Err(err) => return Err(err),
    }
    let tag_repr = py_repr_string(tag)?;
    Err(PyTypeError::new_err(format!(
        "Invalid tag name {}",
        tag_repr
    )))
}

fn desc_filter_from_py_tag(tag: Option<&Bound<'_, PyAny>>) -> PyResult<DescFilter> {
    let Some(tag) = tag else {
        return Ok(DescFilter::All);
    };
    if tag.is_none() {
        return Ok(DescFilter::All);
    }
    if let Ok(value) = tag.extract::<&str>() {
        return Ok(DescFilter::parse(Some(value)));
    }
    match tag.getattr("text") {
        Ok(text) => {
            if let Ok(value) = text.extract::<&str>() {
                return Ok(DescFilter::parse(Some(value)));
            }
        }
        Err(err) if err.is_instance_of::<PyAttributeError>(tag.py()) => {}
        Err(err) => return Err(err),
    }
    let tag_repr = py_repr_string(tag)?;
    Err(PyTypeError::new_err(format!(
        "Invalid tag name {}",
        tag_repr
    )))
}

#[derive(Debug)]
enum BulkScanError {
    Value(String),
    Runtime(&'static str),
}

impl BulkScanError {
    fn into_pyerr(self) -> PyErr {
        match self {
            BulkScanError::Value(message) => PyValueError::new_err(message),
            BulkScanError::Runtime(message) => PyRuntimeError::new_err(message),
        }
    }
}

#[inline(always)]
fn matching_attr_value<'a>(
    doc: &'a UDocument<'a>,
    id: NodeId,
    attr_ns: Option<&str>,
    attr_local: &str,
) -> Option<&'a str> {
    doc.get_attribute_exact(id, attr_ns, attr_local)
}

fn collect_text_detached(doc: &UDocument<'_>, start: NodeId, filter: &DescFilter) -> Vec<String> {
    let (mode, ns, local) = filter.as_scan_args();
    let mut ids = Vec::new();
    doc.scan_descendants_matching(start, mode, ns, local, usize::MAX, &mut ids);
    let mut values = Vec::with_capacity(ids.len());
    for id in ids {
        let text = match doc.node_kind_tag_of(id) {
            Some(NodeKindTag::Element) => leading_text_run_detached(doc, id),
            Some(NodeKindTag::Comment) => doc.comment_text(id).map(str::to_string),
            Some(NodeKindTag::ProcessingInstruction) => {
                doc.pi_parts(id).and_then(|(_, d)| d.map(str::to_string))
            }
            _ => None,
        };
        if let Some(text) = text {
            values.push(text.trim().to_string());
        }
    }
    values
}

fn collect_attr_detached(
    doc: &UDocument<'_>,
    start: NodeId,
    filter: &DescFilter,
    attr_ns: Option<&str>,
    attr_local: &str,
) -> Vec<String> {
    let (mode, ns, local) = filter.as_scan_args();
    let mut ids = Vec::new();
    doc.scan_descendants_matching(start, mode, ns, local, usize::MAX, &mut ids);
    let mut values = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(value) = matching_attr_value(doc, id, attr_ns, attr_local) {
            values.push(value.to_string());
        }
    }
    values
}

fn leading_text_run_detached(doc: &UDocument<'_>, id: NodeId) -> Option<String> {
    let mut out: Option<String> = None;
    let mut child = doc.first_child(id);
    while let Some(cid) = child {
        match doc.text_content(cid) {
            Some(s) => {
                out.get_or_insert_with(String::new).push_str(s);
                child = doc.next_sibling(cid);
            }
            None => break,
        }
    }
    out
}

fn collect_grouped_text_detached(
    doc: &UDocument<'_>,
    start: NodeId,
    group_filter: &DescFilter,
    item_filter: &DescFilter,
    attr_ns: Option<&str>,
    attr_local: &str,
    value_filter: &DescFilter,
) -> Vec<(Option<String>, Vec<String>)> {
    let mut out = Vec::new();
    let (gm, gns, gl) = group_filter.as_scan_args();
    let (im, ins, il) = item_filter.as_scan_args();
    let (vm, vns, vl) = value_filter.as_scan_args();
    let mut groups = Vec::new();
    doc.scan_descendants_matching(start, gm, gns, gl, usize::MAX, &mut groups);
    let mut items = Vec::new();
    let mut vals = Vec::new();
    for group_id in groups {
        items.clear();
        doc.scan_descendants_matching(group_id, im, ins, il, usize::MAX, &mut items);
        for &item_id in &items {
            let key = matching_attr_value(doc, item_id, attr_ns, attr_local).map(str::to_string);
            vals.clear();
            doc.scan_descendants_matching(item_id, vm, vns, vl, usize::MAX, &mut vals);
            let mut values = Vec::with_capacity(vals.len());
            for &value_id in &vals {
                if let Some(text) = leading_text_run_detached(doc, value_id) {
                    values.push(text.trim().to_string());
                }
            }
            out.push((key, values));
        }
    }
    out
}

fn sum_int_attr_detached(
    doc: &UDocument<'_>,
    start: NodeId,
    filter: &DescFilter,
    attr_ns: Option<&str>,
    attr_local: &str,
) -> Result<i64, BulkScanError> {
    let (mode, ns, local) = filter.as_scan_args();
    let mut ids = Vec::new();
    doc.scan_descendants_matching(start, mode, ns, local, usize::MAX, &mut ids);
    let mut total = 0i64;
    for id in ids {
        let Some(value) = matching_attr_value(doc, id, attr_ns, attr_local) else {
            continue;
        };
        let parsed = value.trim().parse::<i64>().map_err(|_| {
            BulkScanError::Value(format!(
                "attribute {} is not a valid integer: {:?}",
                clark_key_from_parts(attr_ns, attr_local),
                value
            ))
        })?;
        total = total.checked_add(parsed).ok_or_else(|| {
            BulkScanError::Value(format!(
                "integer sum overflowed for attribute {}",
                clark_key_from_parts(attr_ns, attr_local)
            ))
        })?;
    }
    Ok(total)
}

fn clark_key_from_parts(ns: Option<&str>, local: &str) -> String {
    match ns {
        Some(ns) if !ns.is_empty() => format!("{{{}}}{}", ns, local),
        _ => local.to_string(),
    }
}

fn desc_filter_matches(doc: &UDocument<'_>, id: NodeId, filter: &DescFilter) -> bool {
    match filter {
        DescFilter::All => matches!(
            doc.node_kind_tag_of(id),
            Some(NodeKindTag::Element | NodeKindTag::Comment | NodeKindTag::ProcessingInstruction)
        ),
        DescFilter::Elements => doc.node_kind_tag_of(id) == Some(NodeKindTag::Element),
        DescFilter::Named { ns, local } => doc
            .element_qname_parts(id)
            .is_some_and(|(ens, _, elocal)| ens == ns.as_deref() && elocal == local.as_str()),
    }
}

fn postprocess_parse_options_detached(
    doc: &mut UDocument<'_>,
    remove_comments: bool,
    remove_pis: bool,
    strip_cdata: bool,
) {
    let Some(root) = doc.document_element() else {
        return;
    };

    let mut modified = false;
    if remove_comments || remove_pis || strip_cdata {
        let mut stack = vec![root];
        while let Some(parent) = stack.pop() {
            let mut child = doc.first_child(parent);
            while let Some(cid) = child {
                let next = doc.next_sibling(cid);
                let tag = doc.node_kind_tag_of(cid);
                let remove = (tag == Some(NodeKindTag::Comment) && remove_comments)
                    || (tag == Some(NodeKindTag::ProcessingInstruction) && remove_pis);
                if remove {
                    doc.remove_child(parent, cid);
                    release_detached_subtree_payload(doc, cid);
                    modified = true;
                    child = next;
                    continue;
                }

                if strip_cdata && tag == Some(NodeKindTag::CData) {
                    let text = doc.text_content(cid).unwrap_or("").to_string();
                    if let Some(kind) = doc.node_kind_mut(cid) {
                        *kind = NodeKind::Text(Cow::Owned(text));
                        modified = true;
                    }
                }

                if tag == Some(NodeKindTag::Element) {
                    stack.push(cid);
                }
                child = next;
            }
        }
    }

    if modified {
        coalesce_text_subtree(doc, root);
    }
}

fn coalesce_text_subtree(doc: &mut UDocument<'_>, root: NodeId) {
    let mut stack = vec![root];
    while let Some(parent) = stack.pop() {
        let mut run_head: Option<NodeId> = None;
        let mut child = doc.first_child(parent);
        while let Some(cid) = child {
            let next = doc.next_sibling(cid);
            match doc.node_kind_tag_of(cid) {
                Some(NodeKindTag::Text) => {
                    if let Some(head) = run_head {
                        let text = doc.text_content(cid).unwrap_or("").to_string();
                        if let Some(NodeKind::Text(existing)) = doc.node_kind_mut(head) {
                            existing.to_mut().push_str(&text);
                        }
                        doc.remove_child(parent, cid);
                        release_detached_subtree_payload(doc, cid);
                    } else {
                        run_head = Some(cid);
                    }
                }
                Some(NodeKindTag::Element) => {
                    run_head = None;
                    stack.push(cid);
                }
                _ => {
                    run_head = None;
                }
            }
            child = next;
        }
    }
}

#[pyclass]
struct DescendantIterator {
    doc: SharedDoc,
    stack: Vec<NodeId>,
    filter: DescFilter,
}

fn advance_desc_walk(
    doc: &UDocument<'_>,
    stack: &mut Vec<NodeId>,
    filter: &DescFilter,
) -> Option<NodeId> {
    while let Some(id) = stack.pop() {
        let start = stack.len();
        let mut child = doc.first_child(id);
        while let Some(cid) = child {
            stack.push(cid);
            child = doc.next_sibling(cid);
        }
        stack[start..].reverse();

        if desc_filter_matches(doc, id, filter) {
            return Some(id);
        }
    }
    None
}

fn advance_desc_walk_raw(
    doc: &UDocument<'_>,
    stack: &mut Vec<NodeId>,
    mode: u8,
    ns: Option<&str>,
    local: &str,
) -> Option<NodeId> {
    while let Some(id) = stack.pop() {
        let start = stack.len();
        let mut child = doc.first_child(id);
        while let Some(cid) = child {
            stack.push(cid);
            child = doc.next_sibling(cid);
        }
        stack[start..].reverse();

        let matched = match mode {
            0 => matches!(
                doc.node_kind_tag_of(id),
                Some(
                    NodeKindTag::Element
                        | NodeKindTag::Comment
                        | NodeKindTag::ProcessingInstruction
                )
            ),
            1 => doc.node_kind_tag_of(id) == Some(NodeKindTag::Element),
            _ => doc
                .element_qname_parts(id)
                .is_some_and(|(ens, _, elocal)| ens == ns && elocal == local),
        };
        if matched {
            return Some(id);
        }
    }
    None
}

#[pymethods]
impl DescendantIterator {
    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(&mut self, py: Python<'_>) -> PyResult<Option<Node>> {
        let guard = self.doc.read_gil(py)?;
        Ok(
            advance_desc_walk(guard.doc(), &mut self.stack, &self.filter).map(|id| Node {
                doc: Arc::clone(&self.doc),
                id,
            }),
        )
    }
}

// ---------------------------------------------------------------------------
// ProxyDescendantIterator (freelist + flat compact scan + adaptive batching)
// ---------------------------------------------------------------------------

struct DescIterState {
    root_id: NodeId,
    use_compact: bool,
    compact_pos: usize,
    compact_end: usize,
    compact_ns_id: u16,
    mut_gen: u64,
    stack: Vec<NodeId>,
    buffer: Vec<NodeId>,
    buffer_index: usize,
    batch_limit: usize,
}

/// Rebuild the pre-order DFS continuation stack when a document is mutated
/// mid-iteration while `ProxyDescendantIterator` was on the compact flat-scan
/// path. `compact_pos` is the index immediately after the last yielded node.
fn rebuild_dfs_stack_after_compact_mutation(
    doc: &UDocument<'_>,
    root_id: NodeId,
    compact_pos: usize,
    compact_end: usize,
    stack: &mut Vec<NodeId>,
) {
    stack.clear();
    if compact_pos <= root_id.index() {
        stack.push(root_id);
        return;
    }
    let last_id = NodeId::new(compact_pos - 1);
    let last_attached = last_id == root_id || {
        let mut p = doc.parent(last_id);
        let mut ok = false;
        while let Some(pid) = p {
            if pid == root_id {
                ok = true;
                break;
            }
            p = doc.parent(pid);
        }
        ok
    };

    if last_attached {
        // Collect ancestor chain [last_id, parent(last_id), ..., child_of_root].
        let mut chain: Vec<NodeId> = Vec::new();
        let mut cur = last_id;
        while cur != root_id {
            chain.push(cur);
            match doc.parent(cur) {
                Some(p) => cur = p,
                None => break,
            }
        }
        // Push following siblings from shallowest ancestor down to `last_id`
        // (reversed per level so earlier siblings sit on top of the LIFO stack).
        for &anc in chain.iter().rev() {
            let start = stack.len();
            let mut sib = doc.next_sibling(anc);
            while let Some(sid) = sib {
                stack.push(sid);
                sib = doc.next_sibling(sid);
            }
            stack[start..].reverse();
        }
        // Push `last_id`'s children on top so its subtree is visited next.
        let start = stack.len();
        let mut child = doc.first_child(last_id);
        while let Some(cid) = child {
            stack.push(cid);
            child = doc.next_sibling(cid);
        }
        stack[start..].reverse();
        return;
    }

    // Fallback if `last_id` itself was detached: locate the first still-attached
    // node in `compact_pos..compact_end` under `root_id` and resume from it.
    for idx in compact_pos..compact_end {
        let cand = NodeId::new(idx);
        let mut p = doc.parent(cand);
        let mut under_root = false;
        while let Some(pid) = p {
            if pid == root_id {
                under_root = true;
                break;
            }
            p = doc.parent(pid);
        }
        if under_root {
            let mut chain: Vec<NodeId> = Vec::new();
            let mut cur = cand;
            while cur != root_id {
                chain.push(cur);
                match doc.parent(cur) {
                    Some(p) => cur = p,
                    None => break,
                }
            }
            for &anc in chain.iter().rev() {
                let start = stack.len();
                let mut sib = doc.next_sibling(anc);
                while let Some(sid) = sib {
                    stack.push(sid);
                    sib = doc.next_sibling(sid);
                }
                stack[start..].reverse();
            }
            stack.push(cand);
            return;
        }
    }
}

/// Frozen, freelist-pooled pre-order descendant iterator yielding identity-stable
/// `_Element` proxies with adaptive batching (`1 -> 16 -> 128`) over `CompactTree`
/// slices and automatic DFS fallback if the document is mutated mid-iteration.
#[pyclass(frozen, freelist = 1024)]
struct ProxyDescendantIterator {
    holder: Py<DocHolderBase>,
    mode: u8,
    tag_obj: Option<Py<PyString>>,
    ns_end: usize,
    local_start: usize,
    owned_ns: Option<String>,
    owned_local: String,
    state: UnsafeCell<DescIterState>,
}

// SAFETY: `state` is only ever accessed from `__next__` while holding the GIL.
unsafe impl Send for ProxyDescendantIterator {}
unsafe impl Sync for ProxyDescendantIterator {}

#[pymethods]
impl ProxyDescendantIterator {
    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(&self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        let buffered = {
            let st = unsafe { &mut *self.state.get() };
            if st.buffer_index < st.buffer.len() {
                let id = st.buffer[st.buffer_index];
                st.buffer_index += 1;
                Some(id)
            } else {
                None
            }
        };
        let next_id = if buffered.is_some() {
            buffered
        } else {
            // Acquire the read lock before borrowing `self.state` mutably so
            // a GIL release while waiting cannot alias `&mut DescIterState`.
            let guard = self.holder.get().shared.read_gil(py)?;
            let st = unsafe { &mut *self.state.get() };
            if st.buffer_index < st.buffer.len() {
                let id = st.buffer[st.buffer_index];
                st.buffer_index += 1;
                Some(id)
            } else {
                let doc = guard.doc();
                let (ns_slice, local_slice): (Option<&str>, &str) = match &self.tag_obj {
                    Some(obj) => {
                        let s = pystr_as_str(py, obj.bind(py))?;
                        let ns = if self.ns_end > 0 {
                            Some(&s[1..self.ns_end])
                        } else {
                            None
                        };
                        (ns, &s[self.local_start..])
                    }
                    None => (self.owned_ns.as_deref(), self.owned_local.as_str()),
                };

                if st.use_compact && guard.mut_gen == st.mut_gen {
                    if st.batch_limit == 1 {
                        let found = doc.compact_scan_next(
                            &mut st.compact_pos,
                            st.compact_end,
                            self.mode,
                            st.compact_ns_id,
                            local_slice,
                        );
                        st.batch_limit = 16;
                        found
                    } else {
                        st.buffer.clear();
                        st.buffer_index = 0;
                        doc.compact_scan_batch(
                            &mut st.compact_pos,
                            st.compact_end,
                            self.mode,
                            st.compact_ns_id,
                            local_slice,
                            st.batch_limit,
                            &mut st.buffer,
                        );
                        st.batch_limit = (st.batch_limit * 4).min(128);
                        if st.buffer.is_empty() {
                            None
                        } else {
                            st.buffer_index = 1;
                            Some(st.buffer[0])
                        }
                    }
                } else {
                    if st.use_compact {
                        st.use_compact = false;
                        rebuild_dfs_stack_after_compact_mutation(
                            doc,
                            st.root_id,
                            st.compact_pos,
                            st.compact_end,
                            &mut st.stack,
                        );
                    }
                    if st.batch_limit == 1 {
                        let found = advance_desc_walk_raw(
                            doc,
                            &mut st.stack,
                            self.mode,
                            ns_slice,
                            local_slice,
                        );
                        st.batch_limit = 16;
                        found
                    } else {
                        st.buffer.clear();
                        st.buffer_index = 0;
                        while st.buffer.len() < st.batch_limit {
                            let Some(id) = advance_desc_walk_raw(
                                doc,
                                &mut st.stack,
                                self.mode,
                                ns_slice,
                                local_slice,
                            ) else {
                                break;
                            };
                            st.buffer.push(id);
                        }
                        st.batch_limit = (st.batch_limit * 4).min(128);
                        if st.buffer.is_empty() {
                            None
                        } else {
                            st.buffer_index = 1;
                            Some(st.buffer[0])
                        }
                    }
                }
            }
        };
        match next_id {
            Some(id) => Ok(Some(DocHolderBase::proxy_for_id(
                self.holder.bind(py),
                id.index(),
            )?)),
            None => Ok(None),
        }
    }
}

// ---------------------------------------------------------------------------
// ProxyChildIterator (frozen + freelist + zero-RefCell + zero-clone_ref)
// ---------------------------------------------------------------------------

/// Frozen, freelist-pooled direct-child iterator yielding identity-stable
/// `_Element` proxies for element, comment, and processing-instruction children.
#[pyclass(frozen, freelist = 1024)]
struct ProxyChildIterator {
    holder: Py<DocHolderBase>,
    next: Cell<Option<NodeId>>,
}

// SAFETY: `next` is only ever accessed from `__next__` while holding the GIL.
unsafe impl Send for ProxyChildIterator {}
unsafe impl Sync for ProxyChildIterator {}

#[pymethods]
impl ProxyChildIterator {
    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(&self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        if self.next.get().is_none() {
            return Ok(None);
        }
        let found = {
            let guard = self.holder.get().shared.read_gil(py)?;
            let Some(cid) = self.next.get() else {
                return Ok(None);
            };
            let doc = guard.doc();
            let mut cur = cid;
            let mut result = None;
            loop {
                let after = doc.next_sibling(cur);
                if matches!(
                    doc.node_kind_tag_of(cur),
                    Some(
                        NodeKindTag::Element
                            | NodeKindTag::Comment
                            | NodeKindTag::ProcessingInstruction
                    )
                ) {
                    result = Some(cur);
                    self.next.set(after);
                    break;
                }
                match after {
                    Some(n) => cur = n,
                    None => {
                        self.next.set(None);
                        break;
                    }
                }
            }
            result
        };
        match found {
            Some(id) => Ok(Some(DocHolderBase::proxy_for_id(
                self.holder.bind(py),
                id.index(),
            )?)),
            None => Ok(None),
        }
    }
}

// ---------------------------------------------------------------------------
// IterParse - native pull-parser backed etree.iterparse
// ---------------------------------------------------------------------------

const ITERPARSE_YIELD_BATCH: usize = 64;

#[derive(Clone, Copy)]
struct IterparseEventSet {
    start: bool,
    end: bool,
    comment: bool,
    pi: bool,
    start_ns: bool,
    end_ns: bool,
}

impl IterparseEventSet {
    fn parse(events: Vec<String>) -> PyResult<Self> {
        let mut set = IterparseEventSet {
            start: false,
            end: false,
            comment: false,
            pi: false,
            start_ns: false,
            end_ns: false,
        };
        for event in events {
            match event.as_str() {
                "start" => set.start = true,
                "end" => set.end = true,
                "comment" => set.comment = true,
                "pi" => set.pi = true,
                "start-ns" => set.start_ns = true,
                "end-ns" => set.end_ns = true,
                _ => {
                    return Err(PyValueError::new_err(format!(
                        "unsupported iterparse event: {}",
                        event
                    )));
                }
            }
        }
        Ok(set)
    }
}

enum IterPullEvent {
    StartNamespace {
        prefix: Option<String>,
        uri: String,
    },
    EndNamespace,
    StartElement {
        name: UQName<'static>,
        attributes: Vec<uppsala::Attribute<'static>>,
        namespace_declarations: Vec<(Cow<'static, str>, Cow<'static, str>)>,
    },
    EndElement {
        name: UQName<'static>,
    },
    Text {
        content: String,
    },
    CData {
        content: String,
    },
    Comment {
        content: String,
    },
    ProcessingInstruction {
        pi: uppsala::ProcessingInstruction<'static>,
    },
}

#[allow(clippy::too_many_arguments)]
fn collect_iterparse_events(
    input: &str,
    max_depth: Option<u32>,
    max_entity_expansion: Option<usize>,
    namespace_aware: Option<bool>,
    forbid_dtd: Option<bool>,
    forbid_entities: Option<bool>,
) -> XmlResult<VecDeque<IterPullEvent>> {
    let mut parser = match namespace_aware {
        Some(false) => UPullParser::with_namespace_aware(input, false),
        _ => UPullParser::new(input),
    };
    if let Some(d) = max_depth {
        parser = parser.with_max_depth(d);
    }
    if let Some(b) = max_entity_expansion {
        parser = parser.with_max_entity_expansion(b);
    }
    if let Some(true) = forbid_dtd {
        parser = parser.with_forbid_dtd(true);
    }
    if let Some(true) = forbid_entities {
        parser = parser.with_forbid_entities(true);
    }

    let mut out = VecDeque::new();
    while let Some(event) = parser.next_event()? {
        match event {
            UPullEvent::XmlDeclaration(_) | UPullEvent::Doctype(_) => {}
            UPullEvent::StartNamespace { prefix, uri } => {
                out.push_back(IterPullEvent::StartNamespace {
                    prefix: prefix.map(|p| p.into_owned()),
                    uri: uri.into_owned(),
                });
            }
            UPullEvent::EndNamespace => out.push_back(IterPullEvent::EndNamespace),
            UPullEvent::StartElement {
                name,
                attributes,
                namespace_declarations,
                ..
            } => {
                out.push_back(IterPullEvent::StartElement {
                    name: name.into_static(),
                    attributes: attributes.into_iter().map(|a| a.into_static()).collect(),
                    namespace_declarations: namespace_declarations
                        .into_iter()
                        .map(|(p, u)| (Cow::Owned(p.into_owned()), Cow::Owned(u.into_owned())))
                        .collect(),
                });
            }
            UPullEvent::EndElement { name, .. } => {
                out.push_back(IterPullEvent::EndElement {
                    name: name.into_static(),
                });
            }
            UPullEvent::Text { content, .. } => {
                out.push_back(IterPullEvent::Text {
                    content: content.into_owned(),
                });
            }
            UPullEvent::CData { content, .. } => {
                out.push_back(IterPullEvent::CData {
                    content: content.into_owned(),
                });
            }
            UPullEvent::Comment { content, .. } => {
                out.push_back(IterPullEvent::Comment {
                    content: content.into_owned(),
                });
            }
            UPullEvent::ProcessingInstruction { pi, .. } => {
                out.push_back(IterPullEvent::ProcessingInstruction {
                    pi: pi.into_static(),
                });
            }
        }
    }
    Ok(out)
}

#[pyclass(name = "_IterParse")]
struct IterParse {
    holder: Py<PyAny>,
    doc: SharedDoc,
    state: Arc<Mutex<IterParseState>>,
}

struct IterParseState {
    input_events: VecDeque<IterPullEvent>,
    stack: Vec<NodeId>,
    events: IterparseEventSet,
    remove_comments: bool,
    remove_pis: bool,
    strip_cdata: bool,
    tag: Option<String>,
    root_id: Option<NodeId>,
    pending: VecDeque<IterYield>,
    done: bool,
}

enum IterYield {
    Element {
        event_name: &'static str,
        id: NodeId,
    },
    Namespace {
        prefix: Option<String>,
        uri: String,
    },
    EndNamespace,
}

enum IterStepError {
    Xml(XmlError),
    Runtime(String),
}

impl IterStepError {
    fn into_pyerr(self, py: Python<'_>) -> PyErr {
        match self {
            IterStepError::Xml(e) => match ETREE_XML_SYNTAX_ERROR.get(py) {
                Some(cls) => PyErr::from_type(cls.bind(py).clone(), e.to_string()),
                None => xml_error_to_pyerr(e),
            },
            IterStepError::Runtime(e) => PyRuntimeError::new_err(e),
        }
    }
}

type IterStepResult<T> = Result<T, IterStepError>;

impl IterParse {
    #[allow(clippy::too_many_arguments)]
    fn new(
        py: Python<'_>,
        input: InputBacking,
        holder: Py<PyAny>,
        events: Vec<String>,
        max_depth: Option<u32>,
        max_entity_expansion: Option<usize>,
        namespace_aware: Option<bool>,
        forbid_dtd: Option<bool>,
        forbid_entities: Option<bool>,
        remove_comments: bool,
        remove_pis: bool,
        strip_cdata: bool,
        tag: Option<String>,
    ) -> PyResult<Self> {
        let event_set = IterparseEventSet::parse(events)?;
        let doc = shared_doc_from_holder(py, &holder)?;
        let input_events = py
            .detach(move || {
                collect_iterparse_events(
                    input.as_str(),
                    max_depth,
                    max_entity_expansion,
                    namespace_aware,
                    forbid_dtd,
                    forbid_entities,
                )
            })
            .map_err(|e| IterStepError::Xml(e).into_pyerr(py))?;
        Ok(IterParse {
            holder,
            doc,
            state: Arc::new(Mutex::new(IterParseState {
                input_events,
                stack: Vec::new(),
                events: event_set,
                remove_comments,
                remove_pis,
                strip_cdata,
                tag,
                root_id: None,
                pending: VecDeque::new(),
                done: false,
            })),
        })
    }

    fn proxy_for(&self, py: Python<'_>, id: NodeId) -> PyResult<Py<PyAny>> {
        let holder = self.holder.bind(py).cast::<DocHolderBase>()?;
        DocHolderBase::proxy_for_id(holder, id.index())
    }

    fn event_tuple(
        py: Python<'_>,
        event_name: &'static str,
        value: Py<PyAny>,
    ) -> PyResult<Py<PyAny>> {
        Ok((event_name, value).into_pyobject(py)?.into_any().unbind())
    }

    fn namespace_tuple(py: Python<'_>, prefix: Option<String>, uri: String) -> PyResult<Py<PyAny>> {
        Ok((prefix, uri).into_pyobject(py)?.into_any().unbind())
    }

    fn qname_matches_tag(name: &UQName<'_>, tag: Option<&str>) -> bool {
        let Some(tag) = tag else {
            return true;
        };
        if tag == "*" {
            return true;
        }
        match name.namespace_uri.as_deref() {
            Some(ns) if !ns.is_empty() => {
                tag.len() == ns.len() + name.local_name.len() + 2
                    && tag.as_bytes().first() == Some(&b'{')
                    && &tag[1..1 + ns.len()] == ns
                    && tag.as_bytes().get(1 + ns.len()) == Some(&b'}')
                    && &tag[2 + ns.len()..] == name.local_name.as_ref()
            }
            _ => {
                tag == name.local_name.as_ref()
                    || tag
                        .strip_prefix("{}")
                        .is_some_and(|local| local == name.local_name.as_ref())
            }
        }
    }
}

impl IterParseState {
    fn append_text(
        &mut self,
        detached: &DetachedDoc<OwnedDoc>,
        text: &str,
        cdata: bool,
    ) -> IterStepResult<()> {
        let Some(parent) = self.stack.last().copied() else {
            return Ok(());
        };
        let mut guard = detached
            .try_write()
            .map_err(|e| IterStepError::Runtime(e.to_string()))?;
        let merge_text = !cdata || self.strip_cdata;
        guard.with_doc_mut(|_input, doc| {
            if merge_text {
                if let Some(last) = doc.last_child(parent) {
                    if let Some(NodeKind::Text(existing)) = doc.node_kind_mut(last) {
                        existing.to_mut().push_str(text);
                        return;
                    }
                }
                let id = doc.create_text(Cow::Owned(text.to_string()));
                doc.append_child(parent, id);
            } else {
                let id = doc.create_cdata(Cow::Owned(text.to_string()));
                doc.append_child(parent, id);
            }
        });
        Ok(())
    }

    fn append_comment(
        &mut self,
        detached: &DetachedDoc<OwnedDoc>,
        text: &str,
    ) -> IterStepResult<NodeId> {
        let mut guard = detached
            .try_write()
            .map_err(|e| IterStepError::Runtime(e.to_string()))?;
        let parent = self.stack.last().copied();
        Ok(guard.with_doc_mut(|_input, doc| {
            let id = doc.create_comment(Cow::Owned(text.to_string()));
            let parent = parent.unwrap_or_else(|| doc.root());
            doc.append_child(parent, id);
            id
        }))
    }

    fn append_pi(
        &mut self,
        detached: &DetachedDoc<OwnedDoc>,
        pi: uppsala::ProcessingInstruction<'static>,
    ) -> IterStepResult<NodeId> {
        let mut guard = detached
            .try_write()
            .map_err(|e| IterStepError::Runtime(e.to_string()))?;
        let parent = self.stack.last().copied();
        Ok(guard.with_doc_mut(|_input, doc| {
            let id = doc.create_processing_instruction(pi.target, pi.data);
            let parent = parent.unwrap_or_else(|| doc.root());
            doc.append_child(parent, id);
            id
        }))
    }

    fn append_start(
        &mut self,
        detached: &DetachedDoc<OwnedDoc>,
        name: UQName<'static>,
        attributes: Vec<uppsala::Attribute<'static>>,
        namespace_declarations: Vec<(Cow<'static, str>, Cow<'static, str>)>,
    ) -> IterStepResult<NodeId> {
        let mut guard = detached
            .try_write()
            .map_err(|e| IterStepError::Runtime(e.to_string()))?;
        let parent = self.stack.last().copied();
        Ok(guard.with_doc_mut(|_input, doc| {
            let id = doc.create_element(name);
            if let Some(el) = doc.element_mut(id) {
                el.attributes = attributes;
                el.namespace_declarations = namespace_declarations;
            }
            let parent = parent.unwrap_or_else(|| doc.root());
            doc.append_child(parent, id);
            id
        }))
    }

    fn next_detached(
        &mut self,
        detached: &DetachedDoc<OwnedDoc>,
    ) -> IterStepResult<Option<IterYield>> {
        if let Some(yielded) = self.pending.pop_front() {
            return Ok(Some(yielded));
        }
        if self.done {
            return Ok(None);
        }

        while self.pending.len() < ITERPARSE_YIELD_BATCH {
            let event = match self.input_events.pop_front() {
                Some(event) => event,
                None => {
                    self.done = true;
                    break;
                }
            };

            match event {
                IterPullEvent::StartNamespace { prefix, uri } => {
                    if self.events.start_ns {
                        self.pending.push_back(IterYield::Namespace { prefix, uri });
                    }
                }
                IterPullEvent::EndNamespace => {
                    if self.events.end_ns {
                        self.pending.push_back(IterYield::EndNamespace);
                    }
                }
                IterPullEvent::StartElement {
                    name,
                    attributes,
                    namespace_declarations,
                } => {
                    let should_yield = self.events.start
                        && IterParse::qname_matches_tag(&name, self.tag.as_deref());
                    let id =
                        self.append_start(detached, name, attributes, namespace_declarations)?;
                    if self.root_id.is_none() {
                        self.root_id = Some(id);
                    }
                    self.stack.push(id);
                    if should_yield {
                        self.pending.push_back(IterYield::Element {
                            event_name: "start",
                            id,
                        });
                    }
                }
                IterPullEvent::EndElement { name } => {
                    let id = self.stack.pop().ok_or_else(|| {
                        IterStepError::Runtime("iterparse element stack underflow".to_string())
                    })?;
                    if self.events.end && IterParse::qname_matches_tag(&name, self.tag.as_deref()) {
                        self.pending.push_back(IterYield::Element {
                            event_name: "end",
                            id,
                        });
                    }
                }
                IterPullEvent::Text { content } => {
                    self.append_text(detached, &content, false)?;
                }
                IterPullEvent::CData { content } => {
                    self.append_text(detached, &content, true)?;
                }
                IterPullEvent::Comment { content } => {
                    if !self.remove_comments {
                        let id = self.append_comment(detached, &content)?;
                        if self.events.comment {
                            self.pending.push_back(IterYield::Element {
                                event_name: "comment",
                                id,
                            });
                        }
                    }
                }
                IterPullEvent::ProcessingInstruction { pi } => {
                    if !self.remove_pis {
                        let id = self.append_pi(detached, pi)?;
                        if self.events.pi {
                            self.pending.push_back(IterYield::Element {
                                event_name: "pi",
                                id,
                            });
                        }
                    }
                }
            }
        }

        Ok(self.pending.pop_front())
    }
}

#[pymethods]
impl IterParse {
    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(slf: &Bound<'_, Self>) -> PyResult<Option<Py<PyAny>>> {
        let py = slf.py();
        let (state, detached) = {
            let cell = slf.borrow();
            (
                Arc::clone(&cell.state),
                DocLock::enter_detached(&cell.doc, py)?,
            )
        };
        let yielded = py
            .detach(move || {
                let mut state = state
                    .lock()
                    .map_err(|e| IterStepError::Runtime(e.to_string()))?;
                state.next_detached(&detached)
            })
            .map_err(|e| e.into_pyerr(py))?;
        match yielded {
            None => Ok(None),
            Some(IterYield::Element { event_name, id }) => {
                let proxy = slf.borrow().proxy_for(py, id)?;
                Ok(Some(IterParse::event_tuple(py, event_name, proxy)?))
            }
            Some(IterYield::Namespace { prefix, uri }) => {
                let value = IterParse::namespace_tuple(py, prefix, uri)?;
                Ok(Some(IterParse::event_tuple(py, "start-ns", value)?))
            }
            Some(IterYield::EndNamespace) => {
                Ok(Some(IterParse::event_tuple(py, "end-ns", py.None())?))
            }
        }
    }

    #[getter]
    fn root(&self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        let root_id = self
            .state
            .lock()
            .map_err(|e| PyRuntimeError::new_err(e.to_string()))?
            .root_id;
        match root_id {
            Some(id) => Ok(Some(self.proxy_for(py, id)?)),
            None => Ok(None),
        }
    }
}

// ---------------------------------------------------------------------------
// Document - Python wrapper
// ---------------------------------------------------------------------------

/// An XML document.
///
/// Parse XML with `Document(xml_string)` or `Document.from_bytes(data)`.
/// The document owns all nodes; use `root`, `document_element`, and tree
/// traversal methods to navigate the DOM.
#[pyclass(name = "Document")]
struct Document {
    inner: SharedDoc,
}

/// Metadata returned by `Document._inspect_enveloped_signature`:
/// `(root_node_index, sig_node_index, root_ids, root_ns_decls, root_has_xml_attrs, sig_xml)`.
type EnvelopedSigInfo = (
    usize,
    usize,
    Vec<String>,
    Vec<(String, String)>,
    bool,
    String,
);

/// Summary returned by `Document._stream_c14n`:
/// `(root_ns_decls, root_id_matched, root_has_xml_attrs, duplicate_id)`.
type C14nStreamSummary = (Vec<(String, String)>, bool, bool, Option<String>);

#[pymethods]
impl Document {
    /// Writer-waiting flag and detached token count for concurrency tests.
    fn _lock_contention_state(&self) -> (bool, u32) {
        self.inner.contention_state()
    }

    /// Parse an XML string into a Document.
    ///
    /// Optional keyword arguments override uppsala's safe defaults:
    ///
    /// * ``max_depth`` - maximum element nesting depth (default
    ///   ``DEFAULT_MAX_DEPTH``, from ``uppsala::parser``).
    /// * ``max_entity_expansion`` - maximum total bytes from entity expansion
    ///   (default ``DEFAULT_MAX_ENTITY_EXPANSION``, from ``uppsala::parser``).
    /// * ``namespace_aware`` - when False, disables XML namespace processing.
    /// * ``forbid_dtd`` - when True, reject any ``<!DOCTYPE`` at parse time.
    /// * ``forbid_entities`` - when True, reject ``<!ENTITY>`` declarations
    ///   (general and parameter) while still allowing the rest of a DTD.
    ///
    /// .. warning::
    ///    Do not source the resource-limit kwargs (``max_depth``,
    ///    ``max_entity_expansion``) from untrusted input. An attacker who
    ///    controls those caps can re-enable the corresponding DoS attack class
    ///    (deep-nesting stack overflow, billion-laughs entity expansion). This
    ///    does not apply to ``forbid_dtd`` / ``forbid_entities``, which only
    ///    tighten parsing.
    #[new]
    #[pyo3(signature = (xml, *, max_depth=None, max_entity_expansion=None, namespace_aware=None, forbid_dtd=None, forbid_entities=None))]
    fn new(
        py: Python<'_>,
        xml: Bound<'_, PyString>,
        max_depth: Option<u32>,
        max_entity_expansion: Option<usize>,
        namespace_aware: Option<bool>,
        forbid_dtd: Option<bool>,
        forbid_entities: Option<bool>,
    ) -> PyResult<Self> {
        let backing = extract_str_backing(py, &xml)?;
        let parser = build_parser(
            max_depth,
            max_entity_expansion,
            namespace_aware,
            forbid_dtd,
            forbid_entities,
        );
        let parsed = py.detach(|| OwnedDoc::try_parse_backing(backing, |s| parser.parse(s)));
        let owned = parsed.map_err(|(e, _input)| xml_error_to_pyerr(e))?;
        Ok(Document {
            inner: Arc::new(DocLock::new(owned)),
        })
    }

    /// Parse XML from bytes, with automatic encoding detection (UTF-8/UTF-16,
    /// with or without BOM).
    ///
    /// Optional keyword arguments override uppsala's safe defaults. Encoding
    /// auto-detection is applied in all cases - passing ``max_depth``,
    /// ``max_entity_expansion``, or ``namespace_aware`` does not change how
    /// the bytes are decoded, so UTF-16 input keeps working regardless.
    ///
    /// .. warning::
    ///    Do not source the resource-limit kwargs from untrusted input.
    ///    See :class:`Document` for details.
    #[staticmethod]
    #[pyo3(signature = (data, *, max_depth=None, max_entity_expansion=None, namespace_aware=None, forbid_dtd=None, forbid_entities=None))]
    fn from_bytes(
        py: Python<'_>,
        data: Bound<'_, PyAny>,
        max_depth: Option<u32>,
        max_entity_expansion: Option<usize>,
        namespace_aware: Option<bool>,
        forbid_dtd: Option<bool>,
        forbid_entities: Option<bool>,
    ) -> PyResult<Document> {
        let raw = if let Ok(b) = data.cast::<PyBytes>() {
            RawBytesInput::from_py_bytes(b).map_err(XmlWellFormednessError::new_err)?
        } else {
            let slice: &[u8] = data.extract()?;
            RawBytesInput::from_slice_copy(slice).map_err(XmlWellFormednessError::new_err)?
        };
        let parser = build_parser(
            max_depth,
            max_entity_expansion,
            namespace_aware,
            forbid_dtd,
            forbid_entities,
        );
        enum BytesParseErr {
            Decode(String),
            Parse(XmlError),
        }
        let parsed = py.detach(move || {
            let backing = raw.into_backing().map_err(BytesParseErr::Decode)?;
            OwnedDoc::try_parse_backing(backing, |s| parser.parse(s))
                .map_err(|(e, _)| BytesParseErr::Parse(e))
        });
        let owned = match parsed {
            Ok(doc) => doc,
            Err(BytesParseErr::Decode(msg)) => return Err(XmlWellFormednessError::new_err(msg)),
            Err(BytesParseErr::Parse(e)) => return Err(xml_error_to_pyerr(e)),
        };
        Ok(Document {
            inner: Arc::new(DocLock::new(owned)),
        })
    }

    /// Create a new empty document.
    #[staticmethod]
    fn empty() -> PyResult<Document> {
        Ok(Document {
            inner: Arc::new(DocLock::new(OwnedDoc::from_owned(UDocument::new()))),
        })
    }

    /// The root node of the document (the Document node itself).
    #[getter]
    fn root(&self, py: Python<'_>) -> PyResult<Node> {
        let guard = self.inner.read_gil(py)?;
        Ok(Node {
            doc: Arc::clone(&self.inner),
            id: guard.doc().root(),
        })
    }

    /// The document element (the top-level element), or None.
    #[getter]
    fn document_element(&self, py: Python<'_>) -> PyResult<Option<Node>> {
        let guard = self.inner.read_gil(py)?;
        Ok(guard.doc().document_element().map(|id| Node {
            doc: Arc::clone(&self.inner),
            id,
        }))
    }

    /// The original input text that was parsed to create this document.
    ///
    /// Returns an empty string for programmatically constructed documents.
    #[getter]
    fn input_text(&self, py: Python<'_>) -> PyResult<String> {
        let guard = self.inner.read_gil(py)?;
        Ok(guard.input().to_owned())
    }

    /// Compatibility no-op retained for API stability.
    ///
    /// In the zero-copy document model the decoded input buffer *is* the
    /// document's backing storage, so it cannot be dropped while the document
    /// is alive. Unlike older releases, `input_text` and `Node.source` keep
    /// working after this call.
    fn discard_input(&self) -> PyResult<()> {
        Ok(())
    }

    /// Replace this document from owned XML returned by a sibling extension.
    ///
    /// Callers must use `to_xml_with_options(include_doctype=True)` for the
    /// outbound half of this boundary. The default `to_xml()` deliberately
    /// omits a preserved DOCTYPE and is therefore not a lossless handoff.
    ///
    /// The new tree is imported into the existing arena. The document element
    /// id is preserved for live root views; old descendant handles are detached.
    fn _replace_xml(&self, py: Python<'_>, xml: Bound<'_, PyString>) -> PyResult<()> {
        let backing = extract_str_backing(py, &xml)?;
        let replacement =
            py.detach(|| OwnedDoc::try_parse_backing(backing, |s| UParser::new().parse(s)));
        let replacement = replacement.map_err(|(error, _input)| xml_error_to_pyerr(error))?;
        let mut guard = self.inner.write_gil(py)?;
        if guard.doc().doctype.is_some() && replacement.doc().doctype.is_none() {
            return Err(PyValueError::new_err(
                "replacement XML omitted the document DOCTYPE; serialize with include_doctype=True",
            ));
        }
        guard.with_doc_mut(|_input, doc| doc.replace_tree_from(replacement.doc()));
        Ok(())
    }

    /// Serialize the document to UTF-8 ``bytes`` with formatting options.
    ///
    /// Same output as ``to_xml_with_options`` but delivered as ``bytes``: the
    /// Rust buffer is copied once into the bytes object, instead of being
    /// decoded into a Python ``str`` that a native consumer (pybergshamra)
    /// would immediately re-encode. Sibling extensions use this to receive a
    /// multi-megabyte document with one copy.
    #[pyo3(signature = (indent=None, expand_empty_elements=false, include_doctype=false))]
    fn to_xml_bytes_with_options<'py>(
        &self,
        py: Python<'py>,
        indent: Option<&str>,
        expand_empty_elements: bool,
        include_doctype: bool,
    ) -> PyResult<Bound<'py, PyBytes>> {
        let opts = make_write_options(indent, expand_empty_elements, include_doctype);
        let detached = DocLock::enter_detached(&self.inner, py)?;
        let xml = py
            .detach(move || {
                let guard = detached.try_read()?;
                Ok(guard.doc().to_xml_with_options(&opts))
            })
            .map_err(lock_err_to_pyerr)?;
        Ok(PyBytes::new(py, xml.as_bytes()))
    }

    /// Return the original retained UTF-8 `bytes` or `str` backing this document
    /// without serializing when the document has never been mutated since parse.
    ///
    /// Returns `None` for programmatically constructed or mutated documents.
    fn _raw_source_bytes(&self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        let guard = self.inner.read_gil(py)?;
        if guard.mut_gen != 0 {
            return Ok(None);
        }
        let doc = guard.doc();
        if doc.node_serialized_size_hint(doc.root()) == 0 {
            return Ok(None);
        }
        Ok(guard.cell.borrow_owner().raw_py_object(py))
    }

    /// Inspect a direct-child `<ds:Signature>` of the document element without
    /// serializing the whole tree.
    ///
    /// Returns `(root_node_index, sig_node_index, root_ids, root_ns_decls,
    /// root_has_xml_attrs, sig_xml)` or `None` when the document does not have
    /// a direct-child `<ds:Signature>` on its document element.
    fn _inspect_enveloped_signature(
        &self,
        py: Python<'_>,
        id_attrs: Vec<String>,
    ) -> PyResult<Option<EnvelopedSigInfo>> {
        const DSIG_NS: &str = "http://www.w3.org/2000/09/xmldsig#";
        const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
        let guard = self.inner.read_gil(py)?;
        let doc = guard.doc();
        let Some(root) = doc.document_element() else {
            return Ok(None);
        };
        let mut sig_node = None;
        let mut child = doc.first_child(root);
        while let Some(cid) = child {
            if let Some((ns_uri, _, local)) = doc.element_qname_parts(cid) {
                if ns_uri == Some(DSIG_NS) && local == "Signature" {
                    sig_node = Some(cid);
                }
                // Stop after inspecting the first element child (matches
                // verify()'s "first Signature in document order" guarantee:
                // if a prior element exists it could contain an earlier Signature).
                break;
            }
            child = doc.next_sibling(cid);
        }
        let Some(sig_id) = sig_node else {
            return Ok(None);
        };
        let mut root_ns_decls = Vec::new();
        doc.for_each_ns_decl(root, |pfx, uri| {
            root_ns_decls.push((pfx.to_owned(), uri.to_owned()));
        });
        let mut root_ids = Vec::new();
        let mut root_has_xml_attrs = false;
        let id_refs: Vec<&str> = id_attrs.iter().map(String::as_str).collect();
        doc.for_each_attribute_full(root, |ns_uri, _, local, val| match ns_uri {
            None => {
                if id_refs.contains(&local) {
                    root_ids.push(val.to_owned());
                }
            }
            Some(XML_NS) => {
                root_has_xml_attrs = true;
                if local == "id" {
                    root_ids.push(val.to_owned());
                }
            }
            Some(_) => {}
        });
        let compact = uppsala::XmlWriteOptions::compact();
        let sig_xml = doc.node_to_xml_with_options(sig_id, &compact);
        Ok(Some((
            root.index(),
            sig_id.index(),
            root_ids,
            root_ns_decls,
            root_has_xml_attrs,
            sig_xml,
        )))
    }

    /// Stream Canonical XML 1.0 (Inclusive or Exclusive) chunks directly from
    /// the live document arena to `sink_callback(bytes_chunk)` without
    /// serializing or reparsing the document.
    ///
    /// Returns `(root_ns_decls, root_id_matched, root_has_xml_attrs, duplicate_id)`.
    /// Raises `XmlNamespaceError` on relative namespace URIs (forbidden by
    /// W3C C14N 1.0), `ValueError` when the document carries a DOCTYPE/DTD, or
    /// propagates any exception raised by `sink_callback`.
    #[pyo3(signature = (
        sink_callback,
        *,
        exclusive=true,
        with_comments=false,
        include_top_level_misc=false,
        inclusive_prefixes=None,
        skip_node_index=None,
        id_attrs=None,
        initial_ids=None,
        expected_root_id=None,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn _stream_c14n(
        &self,
        py: Python<'_>,
        sink_callback: Bound<'_, PyAny>,
        exclusive: bool,
        with_comments: bool,
        include_top_level_misc: bool,
        inclusive_prefixes: Option<Vec<String>>,
        skip_node_index: Option<usize>,
        id_attrs: Option<Vec<String>>,
        initial_ids: Option<Vec<String>>,
        expected_root_id: Option<String>,
    ) -> PyResult<C14nStreamSummary> {
        let cb = sink_callback.unbind();
        let incl_owned = inclusive_prefixes.unwrap_or_default();
        let id_owned = id_attrs.unwrap_or_default();
        let initial_owned = initial_ids.unwrap_or_default();
        let detached = DocLock::enter_detached(&self.inner, py)?;
        let result = py
            .detach(move || {
                let guard = detached.try_read().map_err(|msg| {
                    uppsala::C14nStreamError::Callback(PyRuntimeError::new_err(msg))
                })?;
                let incl_refs: Vec<&str> = incl_owned.iter().map(String::as_str).collect();
                let id_refs: Vec<&str> = id_owned.iter().map(String::as_str).collect();
                let initial_refs: Vec<&str> = initial_owned.iter().map(String::as_str).collect();
                let opts = uppsala::C14nStreamOptions {
                    exclusive,
                    with_comments,
                    include_top_level_misc,
                    inclusive_prefixes: &incl_refs,
                    skip_node: skip_node_index.map(uppsala::NodeId::new),
                    id_attrs: &id_refs,
                    initial_ids: &initial_refs,
                    expected_root_id: expected_root_id.as_deref(),
                };
                guard
                    .doc()
                    .stream_c14n_chunks(&opts, |chunk| -> PyResult<()> {
                        Python::attach(|py| {
                            let py_bytes = PyBytes::new(py, chunk);
                            cb.call1(py, (py_bytes,))?;
                            Ok(())
                        })
                    })
            })
            .map_err(|err| match err {
                uppsala::C14nStreamError::Callback(py_err) => py_err,
                uppsala::C14nStreamError::RelativeNamespaceUri(_) => {
                    XmlNamespaceError::new_err(err.to_string())
                }
                uppsala::C14nStreamError::UnsupportedDtd => PyValueError::new_err(err.to_string()),
            })?;
        Ok((
            result.root_ns_decls,
            result.root_id_matched,
            result.root_has_xml_attrs,
            result.duplicate_id,
        ))
    }

    /// Insert an XML fragment as the first child of the document element.
    ///
    /// ``xml`` must parse as a single element (its own namespace declarations
    /// travel with it). The fragment is parsed in a temporary document and
    /// imported natively; nothing else in the tree changes and existing
    /// element proxies stay valid. This is the hook pybergshamra uses to
    /// splice a freshly computed ``<ds:Signature>`` into a signed document
    /// without serializing and reparsing the whole tree.
    fn _prepend_fragment_xml(&self, py: Python<'_>, xml: Bound<'_, PyString>) -> PyResult<()> {
        let backing = extract_str_backing(py, &xml)?;
        let fragment =
            py.detach(|| OwnedDoc::try_parse_backing(backing, |s| UParser::new().parse(s)));
        let fragment = fragment.map_err(|(error, _input)| xml_error_to_pyerr(error))?;
        let fragment_root = fragment
            .doc()
            .document_element()
            .ok_or_else(|| PyValueError::new_err("fragment has no element"))?;
        let mut guard = self.inner.write_gil(py)?;
        guard.with_doc_mut(|_input, doc| {
            let root = doc
                .document_element()
                .ok_or_else(|| PyValueError::new_err("document has no element"))?;
            doc.import_subtree_prepend(fragment.doc(), fragment_root, root)
                .ok_or_else(|| PyValueError::new_err("cannot import fragment"))?;
            Ok(())
        })
    }

    /// The raw ``<!DOCTYPE ...>`` declaration preserved from the source, or None.
    ///
    /// Uppsala preserves the document type declaration verbatim (including the
    /// ``<!DOCTYPE`` and trailing ``>``) for round-trip fidelity, but does not
    /// process it. Returns None for documents without a DOCTYPE or for
    /// programmatically constructed documents. Use
    /// ``to_xml_with_options(include_doctype=True)`` to serialize it back out.
    #[getter]
    fn doctype(&self, py: Python<'_>) -> PyResult<Option<String>> {
        let guard = self.inner.read_gil(py)?;
        Ok(guard.doc().doctype.as_ref().map(|dt| dt.to_string()))
    }

    /// Apply etree XMLParser post-parse transforms natively.
    ///
    /// This is called immediately after parsing and before normal element
    /// proxies are exposed, so it can rewrite/remove nodes without proxy-cache
    /// repair. The work is pure Rust and may touch large trees, so it releases
    /// the GIL while holding the document mutex.
    fn postprocess_parse_options(
        &self,
        py: Python<'_>,
        remove_comments: bool,
        remove_pis: bool,
        strip_cdata: bool,
    ) -> PyResult<()> {
        if !remove_comments && !remove_pis && !strip_cdata {
            return Ok(());
        }
        {
            let guard = self.inner.read_gil(py)?;
            if !guard
                .doc()
                .has_any_misc_kind(remove_comments, remove_pis, strip_cdata)
            {
                return Ok(());
            }
        }
        let detached = DocLock::enter_detached(&self.inner, py)?;
        py.detach(move || {
            let mut guard = detached.try_write()?;
            guard.with_doc_mut(|_input, doc| {
                postprocess_parse_options_detached(doc, remove_comments, remove_pis, strip_cdata)
            });
            Ok::<_, &'static str>(())
        })
        .map_err(PyRuntimeError::new_err)?;
        Ok(())
    }

    /// Find all elements with the given local tag name.
    fn get_elements_by_tag_name(&self, py: Python<'_>, name: &str) -> PyResult<Vec<Node>> {
        let guard = self.inner.read_gil(py)?;
        Ok(guard
            .doc()
            .get_elements_by_tag_name(name)
            .into_iter()
            .map(|nid| Node {
                doc: Arc::clone(&self.inner),
                id: nid,
            })
            .collect())
    }

    /// Find all elements with the given namespace URI and local tag name.
    fn get_elements_by_tag_name_ns(
        &self,
        py: Python<'_>,
        namespace_uri: &str,
        name: &str,
    ) -> PyResult<Vec<Node>> {
        let guard = self.inner.read_gil(py)?;
        Ok(guard
            .doc()
            .get_elements_by_tag_name_ns(namespace_uri, name)
            .into_iter()
            .map(|nid| Node {
                doc: Arc::clone(&self.inner),
                id: nid,
            })
            .collect())
    }

    // -- Tree mutation -------------------------------------------------------

    /// Create a new element node (not yet attached to the tree).
    ///
    /// The namespace URI must be XML-compatible text when present.
    #[pyo3(signature = (local_name, namespace_uri=None, prefix=None))]
    fn create_element(
        &self,
        py: Python<'_>,
        local_name: &str,
        namespace_uri: Option<&str>,
        prefix: Option<&str>,
    ) -> PyResult<Node> {
        validate_ncname(local_name, "element")?;
        let prefix = validate_qname_parts(namespace_uri, prefix)?;
        let mut guard = self.inner.write_gil(py)?;
        let qname = match (namespace_uri, prefix) {
            (Some(ns), Some(p)) => {
                UQName::full(p.to_string(), ns.to_string(), local_name.to_string())
            }
            (Some(ns), None) => UQName::with_namespace(ns.to_string(), local_name.to_string()),
            _ => UQName::local(local_name.to_string()),
        };
        let nid = guard.with_doc_mut(|_input, doc| doc.create_element(qname));
        Ok(Node {
            doc: Arc::clone(&self.inner),
            id: nid,
        })
    }

    /// Create a new text node from XML-compatible text (not yet attached to the tree).
    fn create_text(&self, py: Python<'_>, text: &str) -> PyResult<Node> {
        check_xml_string_compatible(text)?;
        let mut guard = self.inner.write_gil(py)?;
        let nid = guard.with_doc_mut(|_input, doc| doc.create_text(text.to_string()));
        Ok(Node {
            doc: Arc::clone(&self.inner),
            id: nid,
        })
    }

    /// Create a new comment node from XML-compatible text (not yet attached to the tree).
    fn create_comment(&self, py: Python<'_>, text: &str) -> PyResult<Node> {
        check_xml_string_compatible(text)?;
        let mut guard = self.inner.write_gil(py)?;
        let nid = guard.with_doc_mut(|_input, doc| doc.create_comment(text.to_string()));
        Ok(Node {
            doc: Arc::clone(&self.inner),
            id: nid,
        })
    }

    /// Create a new CDATA section node from XML-compatible text (not yet attached to the tree).
    fn create_cdata(&self, py: Python<'_>, text: &str) -> PyResult<Node> {
        check_xml_string_compatible(text)?;
        let mut guard = self.inner.write_gil(py)?;
        let nid = guard.with_doc_mut(|_input, doc| doc.create_cdata(text.to_string()));
        Ok(Node {
            doc: Arc::clone(&self.inner),
            id: nid,
        })
    }

    /// Create a new processing instruction node with XML-compatible data (not yet
    /// attached to the tree).
    fn create_processing_instruction(
        &self,
        py: Python<'_>,
        target: &str,
        data: Option<&str>,
    ) -> PyResult<Node> {
        validate_pi_target(target)?;
        if let Some(data) = data {
            check_xml_string_compatible(data)?;
        }
        let mut guard = self.inner.write_gil(py)?;
        let nid = guard.with_doc_mut(|_input, doc| {
            doc.create_processing_instruction(
                target.to_string(),
                data.map(|s| std::borrow::Cow::Owned(s.to_string())),
            )
        });
        Ok(Node {
            doc: Arc::clone(&self.inner),
            id: nid,
        })
    }

    /// Append a child node to a parent node.
    ///
    /// Both node handles must come from this ``Document`` because the native
    /// DOM interprets their ``NodeId`` values in the receiver document.
    fn append_child(&self, py: Python<'_>, parent: &Node, child: &Node) -> PyResult<()> {
        ensure_node_in_document(&self.inner, parent, "parent")?;
        ensure_node_in_document(&self.inner, child, "child")?;
        let mut guard = self.inner.write_gil(py)?;
        guard.with_doc_mut(|_input, doc| doc.append_child(parent.id, child.id));
        Ok(())
    }

    /// Deep-copy ``source`` (a node from a *different* Document) and its whole
    /// subtree into this document, returning the new detached node.
    #[pyo3(signature = (source, inherit_ns=false))]
    fn import_subtree(&self, py: Python<'_>, source: &Node, inherit_ns: bool) -> PyResult<Node> {
        if Arc::ptr_eq(&self.inner, &source.doc) {
            return Err(PyValueError::new_err(
                "import_subtree requires a node from a different Document",
            ));
        }
        let (src_guard, mut dst_guard) = lock_src_read_dst_write_gil(py, &source.doc, &self.inner)?;
        let new_id = dst_guard
            .with_doc_mut(|_input, doc| {
                doc.import_subtree_with_ns(src_guard.doc(), source.id, inherit_ns, None)
            })
            .ok_or_else(|| {
                PyValueError::new_err("cannot import this node (document root or attribute node)")
            })?;
        Ok(Node {
            doc: Arc::clone(&self.inner),
            id: new_id,
        })
    }

    /// Add or replace an `xmlns` declaration on an element node.
    #[pyo3(signature = (node, prefix, uri))]
    fn set_namespace_declaration(
        &self,
        py: Python<'_>,
        node: &Node,
        prefix: Option<&str>,
        uri: &str,
    ) -> PyResult<()> {
        ensure_node_in_document(&self.inner, node, "node")?;
        let mut guard = self.inner.write_gil(py)?;
        guard.with_doc_mut(|_input, doc| match doc.element_mut(node.id) {
            Some(el) => {
                let prefix = validate_prefix(prefix)?;
                validate_ns_declaration(prefix, uri)?;
                let p = prefix.unwrap_or("");
                match el
                    .namespace_declarations
                    .iter_mut()
                    .find(|(existing, _)| existing.as_ref() == p)
                {
                    Some(slot) => slot.1 = std::borrow::Cow::Owned(uri.to_string()),
                    None => el.namespace_declarations.push((
                        std::borrow::Cow::Owned(p.to_string()),
                        std::borrow::Cow::Owned(uri.to_string()),
                    )),
                }
                Ok(())
            }
            None => Err(PyValueError::new_err("Node is not an element")),
        })
    }

    /// Remove an `xmlns` declaration for `prefix` (`None` or `""` for the
    /// default namespace) directly on an element node.
    #[pyo3(signature = (node, prefix=None))]
    fn remove_namespace_declaration(
        &self,
        py: Python<'_>,
        node: &Node,
        prefix: Option<&str>,
    ) -> PyResult<bool> {
        ensure_node_in_document(&self.inner, node, "node")?;
        let prefix = validate_prefix(prefix)?;
        let mut guard = self.inner.write_gil(py)?;
        guard.with_doc_mut(|_input, doc| {
            if doc.node_kind_tag_of(node.id) != Some(NodeKindTag::Element) {
                return Err(PyValueError::new_err("Node is not an element"));
            }
            Ok(doc.remove_namespace_declaration(node.id, prefix))
        })
    }

    /// Prune unused and redundant namespace declarations in a subtree,
    /// consolidating descendant prefixes to in-scope ancestor and `top_nsmap`
    /// bindings while preserving `keep_ns_prefixes`.
    #[pyo3(signature = (root=None, top_nsmap=None, keep_ns_prefixes=None))]
    fn cleanup_namespaces(
        &self,
        py: Python<'_>,
        root: Option<&Node>,
        top_nsmap: Option<&Bound<'_, PyAny>>,
        keep_ns_prefixes: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        let explicit_id = match root {
            Some(n) => {
                ensure_node_in_document(&self.inner, n, "root")?;
                Some(n.id)
            }
            None => None,
        };
        let top_pairs = extract_cleanup_top_nsmap(top_nsmap)?;
        let keep_list = extract_cleanup_keep_prefixes(keep_ns_prefixes)?;
        let detached = DocLock::enter_detached(&self.inner, py)?;
        let res = py.detach(move || -> Result<(), &'static str> {
            let mut guard = detached.try_write()?;
            let top_refs: Vec<(&str, &str)> = top_pairs
                .iter()
                .map(|(p, u)| (p.as_str(), u.as_str()))
                .collect();
            let keep_refs: Vec<&str> = keep_list.iter().map(String::as_str).collect();
            guard.with_doc_mut(|_input, doc| {
                let Some(target) = explicit_id.or_else(|| doc.document_element()) else {
                    return Ok(());
                };
                if !doc.cleanup_namespaces(target, &top_refs, &keep_refs) {
                    return Err("Node is not an element");
                }
                Ok(())
            })
        });
        match res {
            Ok(()) => Ok(()),
            Err("Node is not an element") => Err(PyValueError::new_err("Node is not an element")),
            Err(msg) => Err(PyRuntimeError::new_err(msg)),
        }
    }

    /// Insert a child node before a reference node.
    fn insert_before(
        &self,
        py: Python<'_>,
        parent: &Node,
        new_child: &Node,
        reference: &Node,
    ) -> PyResult<()> {
        ensure_node_in_document(&self.inner, parent, "parent")?;
        ensure_node_in_document(&self.inner, new_child, "new_child")?;
        ensure_node_in_document(&self.inner, reference, "reference")?;
        let mut guard = self.inner.write_gil(py)?;
        guard.with_doc_mut(|_input, doc| doc.insert_before(parent.id, new_child.id, reference.id));
        Ok(())
    }

    /// Insert a child node after a reference node.
    fn insert_after(
        &self,
        py: Python<'_>,
        parent: &Node,
        new_child: &Node,
        reference: &Node,
    ) -> PyResult<()> {
        ensure_node_in_document(&self.inner, parent, "parent")?;
        ensure_node_in_document(&self.inner, new_child, "new_child")?;
        ensure_node_in_document(&self.inner, reference, "reference")?;
        let mut guard = self.inner.write_gil(py)?;
        guard.with_doc_mut(|_input, doc| doc.insert_after(parent.id, new_child.id, reference.id));
        Ok(())
    }

    /// Remove a child node from its parent.
    fn remove_child(&self, py: Python<'_>, parent: &Node, child: &Node) -> PyResult<()> {
        ensure_node_in_document(&self.inner, parent, "parent")?;
        ensure_node_in_document(&self.inner, child, "child")?;
        let mut guard = self.inner.write_gil(py)?;
        guard.with_doc_mut(|_input, doc| doc.remove_child(parent.id, child.id));
        Ok(())
    }

    /// Replace old_child with new_child under the given parent.
    fn replace_child(
        &self,
        py: Python<'_>,
        parent: &Node,
        new_child: &Node,
        old_child: &Node,
    ) -> PyResult<()> {
        ensure_node_in_document(&self.inner, parent, "parent")?;
        ensure_node_in_document(&self.inner, new_child, "new_child")?;
        ensure_node_in_document(&self.inner, old_child, "old_child")?;
        let mut guard = self.inner.write_gil(py)?;
        guard.with_doc_mut(|_input, doc| doc.replace_child(parent.id, new_child.id, old_child.id));
        Ok(())
    }

    /// Detach a node from its parent, removing it from the tree.
    fn detach(&self, py: Python<'_>, node: &Node) -> PyResult<()> {
        ensure_node_in_document(&self.inner, node, "node")?;
        let mut guard = self.inner.write_gil(py)?;
        guard.with_doc_mut(|_input, doc| doc.detach(node.id));
        Ok(())
    }

    // -- Serialization -------------------------------------------------------

    /// Serialize the document to a compact XML string.
    fn to_xml(&self, py: Python<'_>) -> PyResult<String> {
        let detached = DocLock::enter_detached(&self.inner, py)?;
        py.detach(move || {
            let guard = detached.try_read()?;
            Ok(guard.doc().to_xml())
        })
        .map_err(lock_err_to_pyerr)
    }

    /// Serialize the document to an XML string with formatting options.
    #[pyo3(signature = (indent=None, expand_empty_elements=false, include_doctype=false))]
    fn to_xml_with_options(
        &self,
        py: Python<'_>,
        indent: Option<&str>,
        expand_empty_elements: bool,
        include_doctype: bool,
    ) -> PyResult<String> {
        let opts = make_write_options(indent, expand_empty_elements, include_doctype);
        let detached = DocLock::enter_detached(&self.inner, py)?;
        py.detach(move || {
            let guard = detached.try_read()?;
            Ok(guard.doc().to_xml_with_options(&opts))
        })
        .map_err(lock_err_to_pyerr)
    }

    /// Write the document to a file.
    fn write_to_file(&self, py: Python<'_>, path: &str) -> PyResult<()> {
        let detached = DocLock::enter_detached(&self.inner, py)?;
        let path = path.to_string();
        py.detach(move || {
            let guard = detached.try_read().map_err(str::to_owned)?;
            let mut file =
                std::fs::File::create(&path).map_err(|e| format!("Cannot create file: {}", e))?;
            guard
                .doc()
                .write_to(&mut file)
                .map_err(|e| format!("Write error: {}", e))
        })
        .map_err(PyRuntimeError::new_err)
    }

    // -- XPath ---------------------------------------------------------------

    /// Prepare the document for XPath evaluation (builds internal indices).
    fn prepare_xpath(&self, py: Python<'_>) -> PyResult<()> {
        let mut guard = self.inner.write_gil(py)?;
        guard.prepare_xpath();
        Ok(())
    }

    // -- Dunder methods -------------------------------------------------------

    fn __str__(&self, py: Python<'_>) -> PyResult<String> {
        self.to_xml(py)
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        let guard = self.inner.read_gil(py)?;
        let doc = guard.doc();
        match doc.document_element() {
            Some(id) => match doc.element_qname_parts(id) {
                Some((_, Some(p), local)) => Ok(format!("Document(<{}:{}>)", p, local)),
                Some((_, None, local)) => Ok(format!("Document(<{}>)", local)),
                None => Ok("Document(empty)".into()),
            },
            None => Ok("Document(empty)".into()),
        }
    }

    fn __bool__(&self) -> bool {
        true
    }
}

// ---------------------------------------------------------------------------
// XPathEvaluator
// ---------------------------------------------------------------------------

/// XPath 1.0 expression evaluator.
///
/// Create an evaluator, optionally register namespace prefixes, then
/// call `evaluate()` or `select()` to query a document.
#[pyclass(name = "XPathEvaluator")]
struct XPathEvaluator {
    inner: UXPathEvaluator,
}

#[pymethods]
impl XPathEvaluator {
    /// Create a new XPath evaluator.
    ///
    /// ``max_depth`` overrides the default expression-tree depth cap
    /// (default 32) used to bound recursive parsing of XPath expressions.
    ///
    /// ``max_node_visits`` overrides the default per-evaluation node-visit
    /// budget (default ``DEFAULT_MAX_XPATH_NODE_VISITS``, 100_000) that bounds
    /// how many nodes a single expression may traverse, guarding against
    /// algorithmic-complexity denial-of-service on adversarial documents.
    ///
    /// .. warning::
    ///    Do not source ``max_depth`` or ``max_node_visits`` from untrusted
    ///    input - an attacker who controls these caps can re-enable XPath
    ///    stack-overflow or node-traversal denial-of-service attacks.
    #[new]
    #[pyo3(signature = (*, max_depth=None, max_node_visits=None))]
    fn new(max_depth: Option<u32>, max_node_visits: Option<usize>) -> Self {
        let mut inner = UXPathEvaluator::new();
        if let Some(d) = max_depth {
            inner = inner.with_max_depth(d);
        }
        if let Some(v) = max_node_visits {
            inner = inner.with_max_node_visits(v);
        }
        XPathEvaluator { inner }
    }

    /// Register a namespace prefix for use in XPath expressions.
    fn add_namespace(&mut self, prefix: &str, uri: &str) {
        self.inner.add_namespace(prefix, uri);
    }

    /// Evaluate an XPath expression and return the result.
    ///
    /// Returns a Python object: list of Nodes, bool, float, or str
    /// depending on the XPath result type. If a context node is supplied, it
    /// must belong to ``doc`` because XPath context ``NodeId`` values are
    /// document-scoped.
    #[pyo3(signature = (doc, expr, context=None))]
    fn evaluate<'py>(
        &self,
        py: Python<'py>,
        doc: &Document,
        expr: &str,
        context: Option<&Node>,
    ) -> PyResult<Py<PyAny>> {
        let context_id = match context {
            Some(n) => {
                ensure_node_in_document(&doc.inner, n, "context")?;
                Some(n.id)
            }
            None => None,
        };
        let inner_doc = doc.inner.read_gil(py)?;
        let ctx_id = context_id.unwrap_or_else(|| inner_doc.doc().root());
        let result = self
            .inner
            .evaluate(inner_doc.doc(), ctx_id, expr)
            .map_err(xml_error_to_pyerr)?;
        drop(inner_doc); // release lock before building Python objects
        xpath_value_to_py(py, &doc.inner, result)
    }

    /// Fast etree XPath evaluation: prepares XPath if needed, evaluates, and
    /// converts node-sets directly into `_Element` proxies or `str` values in
    /// Rust without creating throwaway `Node` wrappers or materializing `view_cache`.
    fn evaluate_etree(
        &self,
        py: Python<'_>,
        holder: &Bound<'_, DocHolderBase>,
        node_id: usize,
        expr: &str,
    ) -> PyResult<Py<PyAny>> {
        let shared = Arc::clone(&holder.get().shared);
        let mut guard = shared.write_gil(py)?;
        guard.prepare_xpath();
        let result = self
            .inner
            .evaluate(guard.doc(), NodeId::new(node_id), expr)
            .map_err(xml_error_to_pyerr)?;
        match result {
            UXPathValue::Boolean(b) => {
                drop(guard);
                Ok(b.into_pyobject(py)?.to_owned().into_any().unbind())
            }
            UXPathValue::Number(n) => {
                drop(guard);
                Ok(n.into_pyobject(py)?.into_any().unbind())
            }
            UXPathValue::String(s) => {
                drop(guard);
                Ok(s.into_pyobject(py)?.into_any().unbind())
            }
            UXPathValue::NodeSet(ids) => {
                let doc = guard.doc();
                let mut scalars: Option<Vec<Option<Py<PyString>>>> = None;
                for (i, &nid) in ids.iter().enumerate() {
                    match doc.node_kind_tag_of(nid) {
                        Some(NodeKindTag::Text | NodeKindTag::CData) => {
                            let v = scalars
                                .get_or_insert_with(|| (0..ids.len()).map(|_| None).collect());
                            v[i] = Some(
                                PyString::new(py, doc.text_content(nid).unwrap_or("")).unbind(),
                            );
                        }
                        Some(NodeKindTag::Attribute) => {
                            let v = scalars
                                .get_or_insert_with(|| (0..ids.len()).map(|_| None).collect());
                            v[i] = Some(
                                PyString::new(py, doc.attribute_value(nid).unwrap_or("")).unbind(),
                            );
                        }
                        _ => {}
                    }
                }
                drop(guard);
                let list = PyList::empty(py);
                match scalars {
                    None => {
                        for nid in ids {
                            let proxy = DocHolderBase::proxy_for_id(holder, nid.index())?;
                            list.append(proxy)?;
                        }
                    }
                    Some(mut sc) => {
                        for (i, nid) in ids.into_iter().enumerate() {
                            if let Some(s) = sc[i].take() {
                                list.append(s)?;
                            } else {
                                let proxy = DocHolderBase::proxy_for_id(holder, nid.index())?;
                                list.append(proxy)?;
                            }
                        }
                    }
                }
                Ok(list.unbind().into_any())
            }
        }
    }

    /// Evaluate an XPath expression and return matching nodes.
    ///
    /// If a context node is supplied, it must belong to ``doc`` because XPath
    /// context ``NodeId`` values are document-scoped.
    #[pyo3(signature = (doc, expr, context=None))]
    fn select(
        &self,
        py: Python<'_>,
        doc: &Document,
        expr: &str,
        context: Option<&Node>,
    ) -> PyResult<Vec<Node>> {
        let context_id = match context {
            Some(n) => {
                ensure_node_in_document(&doc.inner, n, "context")?;
                Some(n.id)
            }
            None => None,
        };
        let inner_doc = doc.inner.read_gil(py)?;
        let ctx_id = context_id.unwrap_or_else(|| inner_doc.doc().root());
        let nodes = self
            .inner
            .select_nodes(inner_doc.doc(), ctx_id, expr)
            .map_err(xml_error_to_pyerr)?;
        Ok(nodes
            .into_iter()
            .map(|nid| Node {
                doc: Arc::clone(&doc.inner),
                id: nid,
            })
            .collect())
    }

    fn __repr__(&self) -> String {
        "XPathEvaluator()".into()
    }
}

fn xpath_value_to_py(py: Python<'_>, doc: &SharedDoc, value: UXPathValue) -> PyResult<Py<PyAny>> {
    match value {
        UXPathValue::Boolean(b) => Ok(b.into_pyobject(py)?.to_owned().into_any().unbind()),
        UXPathValue::Number(n) => Ok(n.into_pyobject(py)?.into_any().unbind()),
        UXPathValue::String(s) => Ok(s.into_pyobject(py)?.into_any().unbind()),
        UXPathValue::NodeSet(ids) => {
            let nodes: Vec<Node> = ids
                .into_iter()
                .map(|nid| Node {
                    doc: Arc::clone(doc),
                    id: nid,
                })
                .collect();
            Ok(nodes.into_pyobject(py)?.into_any().unbind())
        }
    }
}

// ---------------------------------------------------------------------------
// ValidationError (Python class for individual XSD errors)
// ---------------------------------------------------------------------------

/// A single XSD validation error with optional location info.
#[pyclass(name = "ValidationError", from_py_object)]
#[derive(Clone)]
struct ValidationErrorPy {
    #[pyo3(get)]
    message: String,
    #[pyo3(get)]
    line: Option<usize>,
    #[pyo3(get)]
    column: Option<usize>,
}

#[pymethods]
impl ValidationErrorPy {
    fn __repr__(&self) -> String {
        match (self.line, self.column) {
            (Some(l), Some(c)) => format!(
                "ValidationError('{}', line={}, column={})",
                self.message, l, c
            ),
            (Some(l), None) => format!("ValidationError('{}', line={})", self.message, l),
            _ => format!("ValidationError('{}')", self.message),
        }
    }

    fn __str__(&self) -> String {
        match (self.line, self.column) {
            (Some(l), Some(c)) => format!("{}:{}: {}", l, c, self.message),
            (Some(l), None) => format!("{}: {}", l, self.message),
            _ => self.message.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// XsdValidator
// ---------------------------------------------------------------------------

/// XSD 1.1 schema validator.
///
/// Load a schema from an XML string, then validate instance documents.
#[pyclass(name = "XsdValidator")]
struct XsdValidator {
    inner: UXsdValidator,
}

#[pymethods]
impl XsdValidator {
    /// Create a validator from an XSD schema string.
    #[new]
    #[pyo3(signature = (schema_xml, *, lenient=false, enforce_qname_length_facets=true))]
    fn new(
        py: Python<'_>,
        schema_xml: &str,
        lenient: bool,
        enforce_qname_length_facets: bool,
    ) -> PyResult<Self> {
        // Schema parse + compile are pure Rust; run them with the GIL
        // released (owned copy of the input crosses into the closure).
        let xml = schema_xml.to_string();
        let options = UXsdOptions {
            lenient,
            enforce_qname_length_facets,
        };
        let built = py.detach(|| {
            let schema_doc = uppsala::parse(&xml)?.into_static();
            UXsdValidator::from_schema_with_options(&schema_doc, None, options)
        });
        Ok(XsdValidator {
            inner: built.map_err(xml_error_to_pyerr)?,
        })
    }

    /// Create a validator from an XSD schema string, resolving external
    /// includes/imports relative to the given base path.
    #[staticmethod]
    #[pyo3(signature = (schema_xml, base_path, *, lenient=false, enforce_qname_length_facets=true))]
    fn from_file(
        py: Python<'_>,
        schema_xml: &str,
        base_path: &str,
        lenient: bool,
        enforce_qname_length_facets: bool,
    ) -> PyResult<XsdValidator> {
        let xml = schema_xml.to_string();
        let base = std::path::PathBuf::from(base_path);
        let options = UXsdOptions {
            lenient,
            enforce_qname_length_facets,
        };
        let built = py.detach(|| {
            let schema_doc = uppsala::parse(&xml)?.into_static();
            UXsdValidator::from_schema_with_options(&schema_doc, Some(base.as_path()), options)
        });
        Ok(XsdValidator {
            inner: built.map_err(xml_error_to_pyerr)?,
        })
    }

    /// Configure whether QName/NOTATION length facets are enforced.
    fn set_enforce_qname_length_facets(&mut self, enforce: bool) {
        self.inner.set_enforce_qname_length_facets(enforce);
    }

    /// Configure lenient validation of built-in datatypes.
    ///
    /// Off by default (strict). When enabled, a handful of built-in datatype
    /// checks that are stricter than libxml2 are relaxed to match it -- notably
    /// ``anyURI`` values containing a space are accepted (libxml2/lxml also
    /// accept them). Turn this on for lxml-compatible validation of real-world
    /// documents (e.g. SAML metadata whose ``anyURI`` values contain spaces).
    fn set_lenient(&mut self, lenient: bool) {
        self.inner.set_lenient(lenient);
    }

    /// Validate an XML document against this schema.
    ///
    /// Returns a list of ValidationError objects. An empty list means valid.
    fn validate(&self, py: Python<'_>, doc: &Document) -> PyResult<Vec<ValidationErrorPy>> {
        let detached = DocLock::enter_detached(&doc.inner, py)?;
        let validator = &self.inner;
        let errors = py
            .detach(move || {
                let inner_doc = detached.try_read()?;
                Ok(validator.validate(inner_doc.doc()))
            })
            .map_err(lock_err_to_pyerr)?;
        Ok(errors
            .into_iter()
            .map(|e| ValidationErrorPy {
                message: e.message,
                line: e.line,
                column: e.column,
            })
            .collect())
    }

    /// Validate one element natively, without an XML round trip.
    fn validate_node(&self, py: Python<'_>, node: &Node) -> PyResult<Vec<ValidationErrorPy>> {
        let detached = DocLock::enter_detached(&node.doc, py)?;
        let id = node.id;
        let validator = &self.inner;
        let errors = py
            .detach(move || {
                let guard = detached.try_read().map_err(str::to_owned)?;
                let source = guard.doc();
                if source.node_kind_tag_of(id) != Some(NodeKindTag::Element) {
                    return Err("validate_node requires an element node".to_string());
                }
                if source.document_element() == Some(id)
                    && validation_default_names(source, id).is_empty()
                {
                    return Ok(validator.validate(source));
                }
                let mut document = UDocument::new();
                let root = document
                    .import_subtree(source, id)
                    .ok_or_else(|| "cannot import validation subtree".to_string())?;
                let mut declarations = Vec::new();
                let mut seen = std::collections::HashSet::new();
                let mut current = Some(id);
                while let Some(ancestor) = current {
                    if source.node_kind_tag_of(ancestor) == Some(NodeKindTag::Element) {
                        source.for_each_ns_decl(ancestor, |prefix, uri| {
                            if seen.insert(prefix.to_string()) {
                                declarations.push((
                                    std::borrow::Cow::Owned(prefix.to_string()),
                                    std::borrow::Cow::Owned(uri.to_string()),
                                ));
                            }
                        });
                    }
                    current = source.parent(ancestor);
                }
                if let Some(element) = document.element_mut(root) {
                    element.namespace_declarations = declarations;
                }
                document.append_child(document.root(), root);
                // Match etree serialization on a detached copy, including
                // inherited defaults and explicit xmlns="" resets.
                for (element_id, uri) in validation_default_names(&document, root) {
                    let element = document.element_mut(element_id).unwrap();
                    element.name = UQName::with_namespace(uri, element.name.local_name.to_string());
                }
                Ok(validator.validate(&document))
            })
            .map_err(PyRuntimeError::new_err)?;
        Ok(errors
            .into_iter()
            .map(|e| ValidationErrorPy {
                message: e.message,
                line: e.line,
                column: e.column,
            })
            .collect())
    }

    /// Former opt-in name of ``validate_node``; kept as an alias.
    fn experimental_validate_node(
        &self,
        py: Python<'_>,
        node: &Node,
    ) -> PyResult<Vec<ValidationErrorPy>> {
        self.validate_node(py, node)
    }

    /// Validate an XML string against this schema. Convenience method.
    ///
    /// Returns a list of ValidationError objects. An empty list means valid.
    fn validate_str(&self, py: Python<'_>, xml: &str) -> PyResult<Vec<ValidationErrorPy>> {
        // Parse + validate detached (see `validate`); owned input only.
        let input = xml.to_string();
        let validator = &self.inner;
        let errors = py
            .detach(|| {
                let doc = uppsala::parse(&input)?.into_static();
                Ok::<_, uppsala::XmlError>(validator.validate(&doc))
            })
            .map_err(xml_error_to_pyerr)?;
        Ok(errors
            .into_iter()
            .map(|e| ValidationErrorPy {
                message: e.message,
                line: e.line,
                column: e.column,
            })
            .collect())
    }

    /// Check if an XML document is valid. Returns True/False.
    fn is_valid(&self, py: Python<'_>, doc: &Document) -> PyResult<bool> {
        let detached = DocLock::enter_detached(&doc.inner, py)?;
        let validator = &self.inner;
        py.detach(move || {
            let inner_doc = detached.try_read()?;
            Ok(validator.validate(inner_doc.doc()).is_empty())
        })
        .map_err(lock_err_to_pyerr)
    }

    /// Check if an XML string is valid. Returns True/False.
    fn is_valid_str(&self, py: Python<'_>, xml: &str) -> PyResult<bool> {
        let input = xml.to_string();
        let validator = &self.inner;
        Ok(py.detach(|| match uppsala::parse(&input) {
            Ok(d) => validator.validate(&d.into_static()).is_empty(),
            Err(_) => false,
        }))
    }

    fn __repr__(&self) -> String {
        "XsdValidator(...)".into()
    }
}

// ---------------------------------------------------------------------------
// XmlWriter - imperative XML builder
// ---------------------------------------------------------------------------

/// An imperative XML builder for constructing XML fragments.
///
/// Use this when you want to build XML output without creating a full DOM.
#[pyclass(name = "XmlWriter")]
struct XmlWriter {
    inner: UXmlWriter,
}

#[pymethods]
impl XmlWriter {
    #[new]
    fn new() -> Self {
        XmlWriter {
            inner: UXmlWriter::new(),
        }
    }

    /// Write an XML declaration: <?xml version="1.0" encoding="UTF-8"?>
    fn write_declaration(&mut self) {
        self.inner.write_declaration();
    }

    /// Write a full XML declaration with custom version, encoding, and standalone.
    #[pyo3(signature = (version="1.0", encoding=None, standalone=None))]
    fn write_declaration_full(
        &mut self,
        version: &str,
        encoding: Option<&str>,
        standalone: Option<bool>,
    ) {
        self.inner
            .write_declaration_full(version, encoding, standalone);
    }

    /// Start an element with the given name and attributes.
    ///
    /// Attributes should be a list of (name, value) tuples.
    #[pyo3(signature = (name, attrs=None))]
    fn start_element(&mut self, name: &str, attrs: Option<Vec<(String, String)>>) -> PyResult<()> {
        validate_xml_name(name, "element")?;
        let attr_refs = writer_attr_refs(&attrs)?;
        self.inner.start_element(name, &attr_refs);
        Ok(())
    }

    /// End the current element.
    fn end_element(&mut self, name: &str) -> PyResult<()> {
        validate_xml_name(name, "element")?;
        self.inner.end_element(name);
        Ok(())
    }

    /// Write a self-closing empty element: <name/>
    #[pyo3(signature = (name, attrs=None))]
    fn empty_element(&mut self, name: &str, attrs: Option<Vec<(String, String)>>) -> PyResult<()> {
        validate_xml_name(name, "element")?;
        let attr_refs = writer_attr_refs(&attrs)?;
        self.inner.empty_element(name, &attr_refs);
        Ok(())
    }

    /// Write an expanded empty element: <name></name>
    #[pyo3(signature = (name, attrs=None))]
    fn empty_element_expanded(
        &mut self,
        name: &str,
        attrs: Option<Vec<(String, String)>>,
    ) -> PyResult<()> {
        validate_xml_name(name, "element")?;
        let attr_refs = writer_attr_refs(&attrs)?;
        self.inner.empty_element_expanded(name, &attr_refs);
        Ok(())
    }

    /// Write text content (auto-escaped).
    fn text(&mut self, content: &str) {
        self.inner.text(content);
    }

    /// Write a CDATA section.
    fn cdata(&mut self, content: &str) {
        self.inner.cdata(content);
    }

    /// Write a comment.
    fn comment(&mut self, content: &str) {
        self.inner.comment(content);
    }

    /// Write a processing instruction.
    fn processing_instruction(&mut self, target: &str, data: Option<&str>) -> PyResult<()> {
        validate_pi_target(target)?;
        self.inner.processing_instruction(target, data);
        Ok(())
    }

    /// Write raw XML content (not escaped).
    fn raw(&mut self, xml: &str) {
        self.inner.raw(xml);
    }

    /// Return the accumulated XML as a string.
    // Exposed to Python as `to_string()`; the Rust name differs so it is not an
    // inherent `to_string` (which would shadow the `ToString`/`Display` idiom).
    #[pyo3(name = "to_string")]
    fn to_string_py(&self) -> String {
        self.inner.as_str().to_string()
    }

    /// Return the accumulated XML as bytes.
    fn to_bytes<'py>(&self, py: Python<'py>) -> Bound<'py, pyo3::types::PyBytes> {
        pyo3::types::PyBytes::new(py, self.inner.as_str().as_bytes())
    }

    fn __str__(&self) -> String {
        self.inner.as_str().to_string()
    }

    fn __repr__(&self) -> String {
        format!("XmlWriter(len={})", self.inner.len())
    }

    fn __len__(&self) -> usize {
        self.inner.len()
    }

    fn __bool__(&self) -> bool {
        !self.inner.is_empty()
    }
}

// ---------------------------------------------------------------------------
// XsdRegex
// ---------------------------------------------------------------------------

/// XSD regular expression pattern matcher.
///
/// Compiles an XSD regex pattern and tests strings against it.
/// XSD regexes are implicitly anchored (must match the full string).
#[pyclass(name = "XsdRegex")]
struct XsdRegex {
    inner: uppsala::xsd_regex::XsdRegex,
    pattern: String,
}

#[pymethods]
impl XsdRegex {
    /// Compile an XSD regex pattern.
    ///
    /// ``max_depth`` overrides the default group-nesting cap (default 64)
    /// applied to the pattern at compile time.
    ///
    /// .. warning::
    ///    Do not source ``max_depth`` from untrusted input - an attacker
    ///    who controls the cap can re-enable regex compiler stack overflows.
    #[new]
    #[pyo3(signature = (pattern, *, max_depth=None))]
    fn new(pattern: &str, max_depth: Option<u32>) -> PyResult<Self> {
        let inner = match max_depth {
            Some(d) => uppsala::xsd_regex::XsdRegex::compile_with_max_depth(pattern, d),
            None => uppsala::xsd_regex::XsdRegex::compile(pattern),
        }
        .map_err(|e| PyValueError::new_err(format!("Invalid XSD regex: {}", e)))?;
        Ok(XsdRegex {
            inner,
            pattern: pattern.to_string(),
        })
    }

    /// Test whether the input string fully matches the pattern.
    ///
    /// ``max_steps`` overrides the default backtracking-step cap
    /// (default 1,000,000). The matcher returns ``False`` when the cap
    /// is reached, which prevents catastrophic-backtracking ReDoS.
    ///
    /// .. warning::
    ///    Do not source ``max_steps`` from untrusted input - an attacker
    ///    who controls the cap can re-enable polynomial-ReDoS attacks.
    #[pyo3(signature = (input, *, max_steps=None))]
    fn is_match(&self, input: &str, max_steps: Option<usize>) -> bool {
        match max_steps {
            Some(n) => self.inner.is_match_with_max_steps(input, n),
            None => self.inner.is_match(input),
        }
    }

    /// The original pattern string.
    #[getter]
    fn pattern(&self) -> &str {
        &self.pattern
    }

    fn __repr__(&self) -> String {
        format!("XsdRegex('{}')", self.pattern)
    }

    fn __str__(&self) -> &str {
        &self.pattern
    }
}

/// A compiled XSLT 1.0 stylesheet.
///
/// Compiling once and transforming many documents avoids re-parsing and
/// re-compiling the stylesheet on every call (the `pyuppsala.etree.XSLT`
/// facade caches one of these per stylesheet). The compiled form fully owns
/// its data, so the stylesheet text need not outlive this object.
#[pyclass(name = "Xslt")]
struct Xslt {
    inner: uppsala::xslt::Stylesheet,
}

/// Opaque literal parameter returned by `Xslt.strparam`.
#[pyclass(frozen, name = "_XsltStringParam")]
struct XsltStringParam {
    value: String,
}

/// Own all values before detaching, preserving dictionary insertion order so
/// expressions can reference previously supplied parameters.
fn xslt_parameters(
    parameters: Option<&Bound<'_, PyDict>>,
    string_parameters: Option<&Bound<'_, PyDict>>,
) -> PyResult<Vec<(String, uppsala::xslt::ParameterValue)>> {
    use uppsala::xslt::ParameterValue;
    let mut result = Vec::new();
    if let Some(strings) = string_parameters {
        for (name, value) in strings.iter() {
            let name: String = name.extract()?;
            if let Some(parameters) = parameters {
                if parameters.contains(&name)? {
                    return Err(PyValueError::new_err(
                        "parameter supplied as both expression and string",
                    ));
                }
            }
            result.push((name, ParameterValue::String(value.extract()?)));
        }
    }
    if let Some(parameters) = parameters {
        for (name, value) in parameters.iter() {
            let value = if let Ok(literal) = value.extract::<PyRef<'_, XsltStringParam>>() {
                ParameterValue::String(literal.value.clone())
            } else {
                ParameterValue::Expression(value.extract()?)
            };
            result.push((name.extract()?, value));
        }
    }
    Ok(result)
}

#[pymethods]
impl Xslt {
    /// Wrap literal text for use in an ordered `parameters` dictionary.
    #[staticmethod]
    fn strparam(value: String) -> XsltStringParam {
        XsltStringParam { value }
    }

    /// Compile an XSLT 1.0 stylesheet from its XML source text.
    ///
    /// ``exslt`` enables the opt-in EXSLT extension-function library
    /// (``str:``/``math:``/``set:``/``exsl:``); ``date:date-time()`` is always
    /// available. Defaults to ``True`` to match lxml, which ships EXSLT on.
    /// ``max_depth`` overrides the template-activation recursion cap.
    #[new]
    #[pyo3(signature = (stylesheet_xml, *, exslt=true, max_depth=None))]
    fn new(
        py: Python<'_>,
        stylesheet_xml: &str,
        exslt: bool,
        max_depth: Option<u32>,
    ) -> PyResult<Self> {
        // Owned copy while attached; stylesheet parse + compile are pure Rust,
        // so they run with the GIL released (see Document::new for the rule).
        let xml = stylesheet_xml.to_string();
        let compiled = py.detach(|| {
            let style_doc = UParser::new().parse(&xml)?;
            uppsala::xslt::Stylesheet::compile(&style_doc)
        });
        let mut sheet = compiled.map_err(xml_error_to_pyerr)?;
        if let Some(d) = max_depth {
            sheet = sheet.set_max_depth(d);
        }
        sheet = sheet.with_exslt(exslt);
        Ok(Xslt { inner: sheet })
    }

    /// Apply the stylesheet to a source XML string, returning the serialized
    /// result. The source is parsed and prepared for XPath internally.
    /// `parameters` supplies XPath expressions; `string_parameters` supplies
    /// literal text. Both mappings are local to this invocation.
    #[pyo3(signature = (source_xml, *, parameters=None, string_parameters=None))]
    fn transform(
        &self,
        py: Python<'_>,
        source_xml: &str,
        parameters: Option<&Bound<'_, PyDict>>,
        string_parameters: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let params = xslt_parameters(parameters, string_parameters)?;
        // Parse + transform are pure Rust over owned data; release the GIL so
        // concurrent transforms (e.g. pyFF's per-entity tidy.xsl) parallelize.
        let xml = source_xml.to_string();
        let sheet = &self.inner;
        py.detach(|| {
            let mut source = UParser::new().parse(&xml)?;
            source.prepare_xpath();
            sheet.transform_with_params(&source, &params)
        })
        .map_err(xml_error_to_pyerr)
    }

    /// Apply the stylesheet directly to a parsed `Document`, returning the
    /// serialized result.
    ///
    /// Unlike `transform`, this never serializes or re-parses the source: the
    /// stylesheet runs over the document's live DOM. For a large document
    /// (e.g. a 100 MB SAML aggregate) that removes one full serialization and
    /// one full parse per transform, and the corresponding transient arena.
    /// The document is prepared for XPath as a side effect (same as calling
    /// `Document.prepare_xpath()`); it is not otherwise mutated. Parameter
    /// mappings have the same invocation-local semantics as `transform`.
    #[pyo3(signature = (document, *, parameters=None, string_parameters=None))]
    fn transform_document(
        &self,
        py: Python<'_>,
        document: &Document,
        parameters: Option<&Bound<'_, PyDict>>,
        string_parameters: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let params = xslt_parameters(parameters, string_parameters)?;
        let detached = DocLock::enter_detached(&document.inner, py)?;
        let sheet = &self.inner;
        let res = py.detach(move || {
            let mut guard = detached.try_write().map_err(Err)?;
            guard.prepare_xpath();
            sheet
                .transform_with_params(guard.doc(), &params)
                .map_err(Ok)
        });
        match res {
            Ok(out) => Ok(out),
            Err(Ok(xml_err)) => Err(xml_error_to_pyerr(xml_err)),
            Err(Err(msg)) => Err(PyRuntimeError::new_err(msg)),
        }
    }
}

// ---------------------------------------------------------------------------
// Module-level convenience functions
// ---------------------------------------------------------------------------

fn shared_doc_from_holder(py: Python<'_>, holder: &Py<PyAny>) -> PyResult<SharedDoc> {
    let holder = holder.bind(py).cast::<DocHolderBase>()?;
    Ok(Arc::clone(&holder.get().shared))
}

/// Create a native pull-backed iterparse iterator from decoded XML text.
#[pyfunction]
#[pyo3(signature = (xml, holder, events, *, max_depth=None, max_entity_expansion=None, namespace_aware=None, forbid_dtd=None, forbid_entities=None, remove_comments=false, remove_pis=false, strip_cdata=true, tag=None))]
#[allow(clippy::too_many_arguments)]
fn iterparse_text(
    py: Python<'_>,
    xml: Bound<'_, PyString>,
    holder: Py<PyAny>,
    events: Vec<String>,
    max_depth: Option<u32>,
    max_entity_expansion: Option<usize>,
    namespace_aware: Option<bool>,
    forbid_dtd: Option<bool>,
    forbid_entities: Option<bool>,
    remove_comments: bool,
    remove_pis: bool,
    strip_cdata: bool,
    tag: Option<String>,
) -> PyResult<IterParse> {
    let backing = extract_str_backing(py, &xml)?;
    IterParse::new(
        py,
        backing,
        holder,
        events,
        max_depth,
        max_entity_expansion,
        namespace_aware,
        forbid_dtd,
        forbid_entities,
        remove_comments,
        remove_pis,
        strip_cdata,
        tag,
    )
}

/// Create a native pull-backed iterparse iterator from XML bytes, using the
/// same BOM/UTF-16 detection as parse_bytes.
#[pyfunction]
#[pyo3(signature = (data, holder, events, *, max_depth=None, max_entity_expansion=None, namespace_aware=None, forbid_dtd=None, forbid_entities=None, remove_comments=false, remove_pis=false, strip_cdata=true, tag=None))]
#[allow(clippy::too_many_arguments)]
fn iterparse_bytes(
    py: Python<'_>,
    data: Bound<'_, PyAny>,
    holder: Py<PyAny>,
    events: Vec<String>,
    max_depth: Option<u32>,
    max_entity_expansion: Option<usize>,
    namespace_aware: Option<bool>,
    forbid_dtd: Option<bool>,
    forbid_entities: Option<bool>,
    remove_comments: bool,
    remove_pis: bool,
    strip_cdata: bool,
    tag: Option<String>,
) -> PyResult<IterParse> {
    let raw = if let Ok(b) = data.cast::<PyBytes>() {
        RawBytesInput::from_py_bytes(b).map_err(XmlWellFormednessError::new_err)?
    } else {
        let slice: &[u8] = data.extract()?;
        RawBytesInput::from_slice_copy(slice).map_err(XmlWellFormednessError::new_err)?
    };
    let backing = py
        .detach(move || raw.into_backing())
        .map_err(XmlWellFormednessError::new_err)?;
    IterParse::new(
        py,
        backing,
        holder,
        events,
        max_depth,
        max_entity_expansion,
        namespace_aware,
        forbid_dtd,
        forbid_entities,
        remove_comments,
        remove_pis,
        strip_cdata,
        tag,
    )
}

/// Parse an XML string and return a Document.
#[pyfunction]
#[pyo3(signature = (xml, *, max_depth=None, max_entity_expansion=None, namespace_aware=None, forbid_dtd=None, forbid_entities=None))]
fn parse(
    py: Python<'_>,
    xml: Bound<'_, PyString>,
    max_depth: Option<u32>,
    max_entity_expansion: Option<usize>,
    namespace_aware: Option<bool>,
    forbid_dtd: Option<bool>,
    forbid_entities: Option<bool>,
) -> PyResult<Document> {
    Document::new(
        py,
        xml,
        max_depth,
        max_entity_expansion,
        namespace_aware,
        forbid_dtd,
        forbid_entities,
    )
}

/// Parse XML bytes and return a Document, with automatic encoding detection.
#[pyfunction]
#[pyo3(signature = (data, *, max_depth=None, max_entity_expansion=None, namespace_aware=None, forbid_dtd=None, forbid_entities=None))]
fn parse_bytes(
    py: Python<'_>,
    data: Bound<'_, PyAny>,
    max_depth: Option<u32>,
    max_entity_expansion: Option<usize>,
    namespace_aware: Option<bool>,
    forbid_dtd: Option<bool>,
    forbid_entities: Option<bool>,
) -> PyResult<Document> {
    Document::from_bytes(
        py,
        data,
        max_depth,
        max_entity_expansion,
        namespace_aware,
        forbid_dtd,
        forbid_entities,
    )
}

/// Zero-copy input item for `parse_many` / `etree_fromstring_many`.
enum RawBatchInput {
    Str(InputBacking),
    Bytes(RawBytesInput),
}

// SAFETY: `InputBacking` and `RawBytesInput` are both `Send`.
unsafe impl Send for RawBatchInput {}

/// GIL-free failure from a `parse_many` worker thread.
enum BatchError {
    /// Byte decode failed (bad UTF-8 / UTF-16); becomes `XmlWellFormednessError`.
    Decode(String),
    /// Parse failed; mapped through `xml_error_to_pyerr` for a faithful type.
    Parse(XmlError),
    /// A worker panicked (a bug, not a normal failure); becomes `RuntimeError`.
    Panic(String),
    /// Wrong Python input type (used by `etree_fromstring_many`).
    Type(String),
}

fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        format!("worker thread panicked: {}", s)
    } else if let Some(s) = payload.downcast_ref::<String>() {
        format!("worker thread panicked: {}", s)
    } else {
        "worker thread panicked".to_string()
    }
}

/// Parse many XML documents in parallel across native threads (zero-copy input).
#[pyfunction]
#[pyo3(signature = (items, *, max_threads=None, max_depth=None, max_entity_expansion=None, namespace_aware=None, forbid_dtd=None, forbid_entities=None))]
#[allow(clippy::too_many_arguments)]
fn parse_many(
    py: Python<'_>,
    items: Bound<'_, PyAny>,
    max_threads: Option<usize>,
    max_depth: Option<u32>,
    max_entity_expansion: Option<usize>,
    namespace_aware: Option<bool>,
    forbid_dtd: Option<bool>,
    forbid_entities: Option<bool>,
) -> PyResult<Vec<Py<PyAny>>> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let mut raw_inputs: Vec<Mutex<Option<Result<RawBatchInput, BatchError>>>> = Vec::new();
    for item in items.try_iter()? {
        let item = item?;
        if let Ok(s) = item.cast::<PyString>() {
            raw_inputs.push(Mutex::new(Some(Ok(RawBatchInput::Str(
                extract_str_backing(py, s)?,
            )))));
        } else if let Ok(b) = item.cast::<PyBytes>() {
            let r = RawBytesInput::from_py_bytes(b)
                .map(RawBatchInput::Bytes)
                .map_err(BatchError::Decode);
            raw_inputs.push(Mutex::new(Some(r)));
        } else {
            let slice: &[u8] = item.extract()?;
            let r = RawBytesInput::from_slice_copy(slice)
                .map(RawBatchInput::Bytes)
                .map_err(BatchError::Decode);
            raw_inputs.push(Mutex::new(Some(r)));
        }
    }

    let n_items = raw_inputs.len();
    if n_items == 0 {
        return Ok(Vec::new());
    }
    let n_threads = max_threads
        .filter(|&t| t > 0)
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
        })
        .min(n_items);

    let results: Vec<std::sync::Mutex<Option<Result<OwnedDoc, BatchError>>>> =
        (0..n_items).map(|_| std::sync::Mutex::new(None)).collect();
    py.detach(|| {
        let next = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..n_threads {
                scope.spawn(|| {
                    let parser = build_parser(
                        max_depth,
                        max_entity_expansion,
                        namespace_aware,
                        forbid_dtd,
                        forbid_entities,
                    );
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= n_items {
                            break;
                        }
                        let raw_opt = raw_inputs[i]
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .take();
                        let parser_ref = &parser;
                        let parsed: Result<OwnedDoc, BatchError> =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                                let backing = match raw_opt {
                                    Some(Ok(RawBatchInput::Str(b))) => b,
                                    Some(Ok(RawBatchInput::Bytes(raw))) => {
                                        raw.into_backing().map_err(BatchError::Decode)?
                                    }
                                    Some(Err(e)) => return Err(e),
                                    None => {
                                        return Err(BatchError::Panic(
                                            "missing batch input".to_string(),
                                        ))
                                    }
                                };
                                OwnedDoc::try_parse_backing(backing, |s| parser_ref.parse(s))
                                    .map_err(|(e, _input)| BatchError::Parse(e))
                            }))
                            .unwrap_or_else(|p| Err(BatchError::Panic(panic_message(p))));
                        *results[i]
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(parsed);
                    }
                });
            }
        });
    });

    results
        .into_iter()
        .map(|slot| {
            let outcome = slot
                .into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .unwrap_or_else(|| {
                    Err(BatchError::Panic(
                        "worker thread produced no result".to_string(),
                    ))
                });
            match outcome {
                Ok(dwi) => Ok(Py::new(
                    py,
                    Document {
                        inner: Arc::new(DocLock::new(dwi)),
                    },
                )?
                .into_any()),
                Err(be) => {
                    let e = match be {
                        BatchError::Decode(msg) => XmlWellFormednessError::new_err(msg),
                        BatchError::Parse(xe) => xml_error_to_pyerr(xe),
                        BatchError::Panic(msg) => PyRuntimeError::new_err(msg),
                        BatchError::Type(msg) => PyTypeError::new_err(msg),
                    };
                    Ok(e.into_value(py).into_any())
                }
            }
        })
        .collect()
}

fn make_etree_syntax_err(py: Python<'_>, msg: String) -> PyErr {
    match ETREE_XML_SYNTAX_ERROR.get(py) {
        Some(cls) => PyErr::from_type(cls.bind(py).clone(), msg),
        None => XmlParseError::new_err(msg),
    }
}

/// Fast native `etree.fromstring(data)` for default parser options:
/// zero-copy buffer borrow + GIL-free AVX2 UTF-8 validation & parsing +
/// direct `Document`/`DocHolderBase`/`_Element` creation in one FFI call.
#[pyfunction]
fn etree_fromstring(py: Python<'_>, data: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    enum RawSingle {
        Str(InputBacking),
        Bytes(RawBytesInput),
    }
    let raw = if let Ok(b) = data.cast::<PyBytes>() {
        RawSingle::Bytes(RawBytesInput::from_py_bytes(b).map_err(|m| make_etree_syntax_err(py, m))?)
    } else if let Ok(s) = data.cast::<PyString>() {
        RawSingle::Str(extract_str_backing(py, s)?)
    } else if let Ok(ba) = data.cast::<pyo3::types::PyByteArray>() {
        // SAFETY: we copy bytes while holding the GIL before releasing it.
        let slice = unsafe { ba.as_bytes() };
        RawSingle::Bytes(
            RawBytesInput::from_slice_copy(slice).map_err(|m| make_etree_syntax_err(py, m))?,
        )
    } else {
        let tname = data.get_type().name()?;
        return Err(PyTypeError::new_err(format!(
            "cannot parse from '{}'",
            tname
        )));
    };

    let parsed: Result<OwnedDoc, String> = py.detach(move || {
        let backing = match raw {
            RawSingle::Str(b) => b,
            RawSingle::Bytes(r) => r.into_backing()?,
        };
        OwnedDoc::try_parse_backing(backing, |s| UParser::new().parse(s))
            .map_err(|(e, _)| xml_error_message(&e))
    });
    let owned = parsed.map_err(|msg| make_etree_syntax_err(py, msg))?;
    let Some(root_id) = owned.doc().document_element() else {
        return Err(make_etree_syntax_err(
            py,
            "Document has no root element".to_string(),
        ));
    };
    let shared: SharedDoc = Arc::new(DocLock::new(owned));
    let doc_py = Py::new(
        py,
        Document {
            inner: Arc::clone(&shared),
        },
    )?;
    let holder = Py::new(py, DocHolderBase::from_parts(py, doc_py, shared))?;
    DocHolderBase::proxy_for_id(holder.bind(py), root_id.index())
}

fn xml_error_message(e: &XmlError) -> String {
    match e {
        XmlError::Parse(pe) => format!("{}:{}: {}", pe.line, pe.column, pe.message),
        XmlError::WellFormedness(we) => format!("{}:{}: {}", we.line, we.column, we.message),
        XmlError::Namespace(ne) => format!("{}:{}: {}", ne.line, ne.column, ne.message),
        XmlError::XPath(xe) => xe.message.clone(),
        XmlError::Validation(ve) => match (ve.line, ve.column) {
            (Some(l), Some(c)) => format!("{}:{}: {}", l, c, ve.message),
            (Some(l), None) => format!("{}: {}", l, ve.message),
            _ => ve.message.clone(),
        },
        XmlError::UnexpectedEof => "Unexpected end of input".to_string(),
    }
}

/// Fast native `etree.fromstring_many(items, max_threads=None)` for default parser options:
/// zero-copy parallel parsing across native threads returning root `_Element` proxies directly.
#[pyfunction]
#[pyo3(signature = (items, max_threads=None))]
fn etree_fromstring_many(
    py: Python<'_>,
    items: Bound<'_, PyAny>,
    max_threads: Option<usize>,
) -> PyResult<Vec<Py<PyAny>>> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let mut raw_inputs: Vec<Mutex<Option<Result<RawBatchInput, BatchError>>>> = Vec::new();
    for item in items.try_iter()? {
        let item = item?;
        if let Ok(b) = item.cast::<PyBytes>() {
            let r = RawBytesInput::from_py_bytes(b)
                .map(RawBatchInput::Bytes)
                .map_err(BatchError::Decode);
            raw_inputs.push(Mutex::new(Some(r)));
        } else if let Ok(s) = item.cast::<PyString>() {
            raw_inputs.push(Mutex::new(Some(Ok(RawBatchInput::Str(
                extract_str_backing(py, s)?,
            )))));
        } else if let Ok(ba) = item.cast::<pyo3::types::PyByteArray>() {
            let slice = unsafe { ba.as_bytes() };
            let r = RawBytesInput::from_slice_copy(slice)
                .map(RawBatchInput::Bytes)
                .map_err(BatchError::Decode);
            raw_inputs.push(Mutex::new(Some(r)));
        } else {
            let tname = item.get_type().name()?;
            raw_inputs.push(Mutex::new(Some(Err(BatchError::Type(format!(
                "cannot parse from '{}'",
                tname
            ))))));
        }
    }

    let n_items = raw_inputs.len();
    if n_items == 0 {
        return Ok(Vec::new());
    }
    let n_threads = max_threads
        .filter(|&t| t > 0)
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
        })
        .min(n_items);

    let results: Vec<std::sync::Mutex<Option<Result<OwnedDoc, BatchError>>>> =
        (0..n_items).map(|_| std::sync::Mutex::new(None)).collect();
    py.detach(|| {
        let next = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..n_threads {
                scope.spawn(|| {
                    let parser = UParser::new();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= n_items {
                            break;
                        }
                        let raw_opt = raw_inputs[i]
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .take();
                        let parser_ref = &parser;
                        let parsed: Result<OwnedDoc, BatchError> =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                                let backing = match raw_opt {
                                    Some(Ok(RawBatchInput::Str(b))) => b,
                                    Some(Ok(RawBatchInput::Bytes(raw))) => {
                                        raw.into_backing().map_err(BatchError::Decode)?
                                    }
                                    Some(Err(e)) => return Err(e),
                                    None => {
                                        return Err(BatchError::Panic(
                                            "missing batch input".to_string(),
                                        ))
                                    }
                                };
                                OwnedDoc::try_parse_backing(backing, |s| parser_ref.parse(s))
                                    .map_err(|(e, _input)| BatchError::Parse(e))
                            }))
                            .unwrap_or_else(|p| Err(BatchError::Panic(panic_message(p))));
                        *results[i]
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(parsed);
                    }
                });
            }
        });
    });

    let mut out = Vec::with_capacity(n_items);
    for slot in results {
        let outcome = slot
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .unwrap_or_else(|| {
                Err(BatchError::Panic(
                    "worker thread produced no result".to_string(),
                ))
            });
        match outcome {
            Ok(owned) => {
                if let Some(root_id) = owned.doc().document_element() {
                    let shared: SharedDoc = Arc::new(DocLock::new(owned));
                    let doc_py = Py::new(
                        py,
                        Document {
                            inner: Arc::clone(&shared),
                        },
                    )?;
                    let holder = Py::new(py, DocHolderBase::from_parts(py, doc_py, shared))?;
                    let proxy = DocHolderBase::proxy_for_id(holder.bind(py), root_id.index())?;
                    out.push(proxy);
                } else {
                    let e = make_etree_syntax_err(py, "Document has no root element".to_string());
                    out.push(e.into_value(py).into_any());
                }
            }
            Err(be) => {
                let e = match be {
                    BatchError::Decode(msg) => make_etree_syntax_err(py, msg),
                    BatchError::Parse(xe) => make_etree_syntax_err(py, xml_error_message(&xe)),
                    BatchError::Type(msg) => PyTypeError::new_err(msg),
                    BatchError::Panic(msg) => PyRuntimeError::new_err(msg),
                };
                out.push(e.into_value(py).into_any());
            }
        }
    }
    Ok(out)
}

/// Fast native `etree.Element(tag)` (when `attrib=None, nsmap=None, **extra` empty):
/// creates a compact root document so subsequent `append()` calls stay compact-to-compact!
#[pyfunction]
fn etree_create_element(
    py: Python<'_>,
    tag: Bound<'_, PyString>,
    ns_registry: &Bound<'_, PyDict>,
) -> PyResult<Py<PyAny>> {
    let s = pystr_as_str(py, &tag)?;
    let (ns, local): (Option<&str>, &str) = if let Some(rest) = s.strip_prefix('{') {
        let Some((uri, local)) = rest.split_once('}') else {
            return Err(PyValueError::new_err(format!("Invalid tag name {:?}", s)));
        };
        if is_ascii_xml_compatible(uri) != Some(true) {
            check_xml_string_compatible(uri)?;
        }
        if is_ascii_ncname(local) != Some(true) {
            validate_ncname(local, "tag")?;
        }
        (if uri.is_empty() { None } else { Some(uri) }, local)
    } else {
        if is_ascii_ncname(s) != Some(true) {
            validate_ncname(s, "tag")?;
        }
        (None, s)
    };

    let (udoc, ns_counter) = if let Some(uri) = ns {
        let reg_pfx_obj = ns_registry.get_item(uri)?;
        let (pfx_owned, counter): (Option<String>, usize) = match reg_pfx_obj {
            Some(obj) => {
                let p: String = obj.extract()?;
                (Some(p), 0)
            }
            None => (None, 1),
        };
        let pfx = pfx_owned.as_deref().unwrap_or("ns0");
        validate_ns_declaration(Some(pfx), uri)?;
        (
            UDocument::create_compact_root_element(local, Some(uri), Some(pfx), &[(pfx, uri)]),
            counter,
        )
    } else {
        (
            UDocument::create_compact_root_element(local, None, None, &[]),
            0,
        )
    };

    let root_id = udoc.document_element().map(|id| id.index()).unwrap_or(1);
    let shared: SharedDoc = Arc::new(DocLock::new(OwnedDoc::from_owned(udoc)));
    let doc_py = Py::new(
        py,
        Document {
            inner: Arc::clone(&shared),
        },
    )?;
    let holder_val = DocHolderBase::from_parts(py, doc_py, shared);
    unsafe {
        (*holder_val.state.get()).ns_counter = ns_counter;
    }
    let holder = Py::new(py, holder_val)?;
    DocHolderBase::proxy_for_id(holder.bind(py), root_id)
}

/// Create a compact-backed standalone `_Element` with explicit namespace
/// declarations (used by `etree.Element(tag, attrib=..., nsmap=..., **extra)`
/// so aggregate containers like SAML `<EntitiesDescriptor>` stay compact!).
#[pyfunction]
#[pyo3(signature = (local, ns=None, prefix=None, ns_decls=vec![], ns_counter=0))]
fn etree_create_element_with_nsmap(
    py: Python<'_>,
    local: &str,
    ns: Option<&str>,
    prefix: Option<&str>,
    ns_decls: Vec<(String, String)>,
    ns_counter: usize,
) -> PyResult<Py<PyAny>> {
    validate_ncname(local, "tag")?;
    let prefix = validate_qname_parts(ns, prefix)?;
    for (p, u) in &ns_decls {
        let pfx_opt = if p.is_empty() { None } else { Some(p.as_str()) };
        if let Some(pfx) = pfx_opt {
            validate_ncname(pfx, "namespace prefix")?;
        }
        validate_ns_declaration(pfx_opt, u.as_str())?;
    }
    let decl_refs: Vec<(&str, &str)> = ns_decls
        .iter()
        .map(|(p, u)| (p.as_str(), u.as_str()))
        .collect();
    let udoc = UDocument::create_compact_root_element(local, ns, prefix, &decl_refs);
    let root_id = udoc.document_element().map(|id| id.index()).unwrap_or(1);
    let shared: SharedDoc = Arc::new(DocLock::new(OwnedDoc::from_owned(udoc)));
    let doc_py = Py::new(
        py,
        Document {
            inner: Arc::clone(&shared),
        },
    )?;
    let holder_val = DocHolderBase::from_parts(py, doc_py, shared);
    unsafe {
        (*holder_val.state.get()).ns_counter = ns_counter;
    }
    let holder = Py::new(py, holder_val)?;
    DocHolderBase::proxy_for_id(holder.bind(py), root_id)
}

/// Extract and validate `top_nsmap` for `cleanup_namespaces`.
fn extract_cleanup_top_nsmap(
    top_nsmap: Option<&Bound<'_, PyAny>>,
) -> PyResult<Vec<(String, String)>> {
    let Some(obj) = top_nsmap else {
        return Ok(Vec::new());
    };
    if obj.is_none() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    if let Ok(dict) = obj.cast::<PyDict>() {
        out.reserve(dict.len());
        for (k, v) in dict.iter() {
            let pfx_owned: Option<String> = if k.is_none() {
                None
            } else {
                Some(
                    k.extract::<String>()
                        .map_err(|_| PyTypeError::new_err("top_nsmap keys must be str or None"))?,
                )
            };
            let uri = v
                .extract::<String>()
                .map_err(|_| PyTypeError::new_err("top_nsmap values must be str"))?;
            let pfx = validate_prefix(pfx_owned.as_deref())?;
            validate_ns_declaration(pfx, &uri)?;
            out.push((pfx.unwrap_or("").to_string(), uri));
        }
    } else {
        let items = obj
            .call_method0("items")
            .map_err(|_| PyTypeError::new_err("top_nsmap must be a mapping of prefix -> URI"))?;
        for pair in items.try_iter()? {
            let pair = pair?;
            let (k, v): (Bound<'_, PyAny>, Bound<'_, PyAny>) = pair
                .extract()
                .map_err(|_| PyTypeError::new_err("top_nsmap items must be (prefix, uri) pairs"))?;
            let pfx_owned: Option<String> = if k.is_none() {
                None
            } else {
                Some(
                    k.extract::<String>()
                        .map_err(|_| PyTypeError::new_err("top_nsmap keys must be str or None"))?,
                )
            };
            let uri = v
                .extract::<String>()
                .map_err(|_| PyTypeError::new_err("top_nsmap values must be str"))?;
            let pfx = validate_prefix(pfx_owned.as_deref())?;
            validate_ns_declaration(pfx, &uri)?;
            out.push((pfx.unwrap_or("").to_string(), uri));
        }
    }
    Ok(out)
}

/// Extract and validate `keep_ns_prefixes` for `cleanup_namespaces`.
fn extract_cleanup_keep_prefixes(
    keep_ns_prefixes: Option<&Bound<'_, PyAny>>,
) -> PyResult<Vec<String>> {
    let Some(obj) = keep_ns_prefixes else {
        return Ok(Vec::new());
    };
    if obj.is_none() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for item in obj.try_iter()? {
        let item = item?;
        if item.is_none() {
            out.push(String::new());
        } else {
            let s = item.extract::<String>().map_err(|_| {
                PyTypeError::new_err("keep_ns_prefixes entries must be str or None")
            })?;
            out.push(s);
        }
    }
    Ok(out)
}

/// Native GIL-released `etree.cleanup_namespaces` entry point.
#[pyfunction]
#[pyo3(signature = (el, top_nsmap=None, keep_ns_prefixes=None))]
fn etree_cleanup_namespaces(
    py: Python<'_>,
    el: &ElementBase,
    top_nsmap: Option<&Bound<'_, PyAny>>,
    keep_ns_prefixes: Option<&Bound<'_, PyAny>>,
) -> PyResult<()> {
    let top_pairs = extract_cleanup_top_nsmap(top_nsmap)?;
    let keep_list = extract_cleanup_keep_prefixes(keep_ns_prefixes)?;
    let shared = Arc::clone(&el.holder_py().get().shared);
    let root_id = NodeId::new(el.node_id.get());
    let detached = DocLock::enter_detached(&shared, py)?;
    let res = py.detach(move || -> Result<(), &'static str> {
        let mut guard = detached.try_write()?;
        let top_refs: Vec<(&str, &str)> = top_pairs
            .iter()
            .map(|(p, u)| (p.as_str(), u.as_str()))
            .collect();
        let keep_refs: Vec<&str> = keep_list.iter().map(String::as_str).collect();
        guard.with_doc_mut(|_input, doc| {
            // Matching lxml: calling cleanup_namespaces on a comment/PI is a no-op.
            let _ = doc.cleanup_namespaces(root_id, &top_refs, &keep_refs);
        });
        Ok(())
    });
    res.map_err(PyRuntimeError::new_err)
}

/// Fast native `etree.tostring` path: serializes directly from `_Element` into
/// the thread-local byte scratch buffer (GIL-free, single-pass compact byte
/// serializer + inline ASCII charrefs + O(1) bare-name check).
/// Returns `Ok(None)` only when the rare default-namespace qualification fallback
/// is required.
#[pyfunction]
fn etree_tostring(
    py: Python<'_>,
    el: &ElementBase,
    pretty_print: bool,
    as_bytes: bool,
    ascii: bool,
) -> PyResult<Option<Py<PyAny>>> {
    let shared = el.shared_doc();
    let id = NodeId::new(el.node_id.get());
    let opts = make_write_options(if pretty_print { Some("  ") } else { None }, false, false);
    let detached = DocLock::enter_detached(&shared, py)?;
    let needs_qualify = py
        .detach(move || {
            let guard = detached.try_read()?;
            let doc = guard.doc();
            let has_empty_xmlns = SERIALIZE_SCRATCH_BYTES.with(|cell| {
                let mut buf = cell.borrow_mut();
                buf.clear();
                doc.write_node_standalone_bytes(id, &opts, ascii && as_bytes, &mut buf);
                if pretty_print && !buf.ends_with(b"\n") {
                    buf.push(b'\n');
                }
                if !doc.can_have_bare_name_under_default_ns() {
                    false
                } else {
                    buf.windows(8).any(|w| w == b"xmlns=\"\"")
                }
            });
            if !has_empty_xmlns {
                return Ok(false);
            }
            let inherited_default = inherited_default_ns_of(doc, id);
            Ok(has_bare_name_under_default_ns_doc(
                doc,
                id,
                inherited_default,
            ))
        })
        .map_err(lock_err_to_pyerr)?;
    if needs_qualify {
        SERIALIZE_SCRATCH_BYTES.with(|cell| {
            release_scratch_bytes(&mut cell.borrow_mut());
        });
        return Ok(None);
    }
    let out = SERIALIZE_SCRATCH_BYTES.with(|cell| {
        let mut buf = cell.borrow_mut();
        let obj = if as_bytes {
            PyBytes::new(py, &buf).into_any().unbind()
        } else {
            // SAFETY: `write_node_standalone_bytes` writes valid UTF-8.
            let text = unsafe { std::str::from_utf8_unchecked(&buf) };
            PyString::new(py, text).into_any().unbind()
        };
        release_scratch_bytes(&mut buf);
        obj
    });
    Ok(Some(out))
}

/// Fast native streaming file writer for `_Element`: writes an optional header
/// (XML declaration / DOCTYPE) followed by wave-parallel compact serialization
/// directly into a buffered file, avoiding 100+ MiB `PyBytes` + Python concat
/// copies. Returns `Ok(false)` only when the rare default-namespace
/// qualification fallback is required (without creating `path`).
#[pyfunction]
#[pyo3(signature = (el, path, header=None, pretty_print=false, ascii=true))]
fn etree_write_file(
    py: Python<'_>,
    el: &ElementBase,
    path: std::path::PathBuf,
    header: Option<Vec<u8>>,
    pretty_print: bool,
    ascii: bool,
) -> PyResult<bool> {
    use std::io::Write;

    enum WriteFileErr {
        Lock(&'static str),
        Io(String),
    }

    let shared = el.shared_doc();
    let id = NodeId::new(el.node_id.get());
    let opts = make_write_options(if pretty_print { Some("  ") } else { None }, false, false);
    let detached = DocLock::enter_detached(&shared, py)?;
    let written = py
        .detach(move || -> Result<bool, WriteFileErr> {
            let guard = detached.try_read().map_err(WriteFileErr::Lock)?;
            let doc = guard.doc();
            if doc.can_have_bare_name_under_default_ns() {
                return Ok(false);
            }
            let file = std::fs::File::create(&path).map_err(|e| {
                WriteFileErr::Io(format!("Failed to create '{}': {}", path.display(), e))
            })?;
            let mut writer = std::io::BufWriter::with_capacity(256 * 1024, file);
            if let Some(ref hdr) = header {
                writer.write_all(hdr).map_err(|e| {
                    WriteFileErr::Io(format!("Failed writing '{}': {}", path.display(), e))
                })?;
            }
            if pretty_print {
                struct LastByteWriter<W> {
                    inner: W,
                    last_byte: Option<u8>,
                }
                impl<W: Write> Write for LastByteWriter<W> {
                    #[inline]
                    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                        let n = self.inner.write(buf)?;
                        if n > 0 {
                            self.last_byte = Some(buf[n - 1]);
                        }
                        Ok(n)
                    }
                    #[inline]
                    fn write_all(&mut self, buf: &[u8]) -> std::io::Result<()> {
                        self.inner.write_all(buf)?;
                        if let Some(&b) = buf.last() {
                            self.last_byte = Some(b);
                        }
                        Ok(())
                    }
                    #[inline]
                    fn flush(&mut self) -> std::io::Result<()> {
                        self.inner.flush()
                    }
                }
                let mut tracking = LastByteWriter {
                    inner: &mut writer,
                    last_byte: None,
                };
                doc.write_node_standalone_to_writer(id, &opts, ascii, &mut tracking)
                    .map_err(|e| {
                        WriteFileErr::Io(format!("Failed writing '{}': {}", path.display(), e))
                    })?;
                if tracking.last_byte != Some(b'\n') {
                    tracking.write_all(b"\n").map_err(|e| {
                        WriteFileErr::Io(format!("Failed writing '{}': {}", path.display(), e))
                    })?;
                }
            } else {
                doc.write_node_standalone_to_writer(id, &opts, ascii, &mut writer)
                    .map_err(|e| {
                        WriteFileErr::Io(format!("Failed writing '{}': {}", path.display(), e))
                    })?;
            }
            writer.flush().map_err(|e| {
                WriteFileErr::Io(format!("Failed flushing '{}': {}", path.display(), e))
            })?;
            Ok(true)
        })
        .map_err(|err| match err {
            WriteFileErr::Lock(msg) => lock_err_to_pyerr(msg),
            WriteFileErr::Io(msg) => pyo3::exceptions::PyOSError::new_err(msg),
        })?;
    Ok(written)
}

// ---------------------------------------------------------------------------
// Native fetch (feature "net"): fetch_many / fetch_and_parse_many
// ---------------------------------------------------------------------------

/// The result of one URL fetch from `fetch_many` / `fetch_and_parse_many`.
#[cfg(feature = "net")]
#[pyclass(name = "FetchResult", frozen)]
struct FetchResult {
    /// The requested URL (as passed in).
    #[pyo3(get)]
    url: String,
    /// HTTP status code (200 for `file://` reads).
    #[pyo3(get)]
    status: u16,
    /// Canonical reason phrase for the status, e.g. "OK".
    #[pyo3(get)]
    reason: String,
    /// Response headers, keys lowercased. Empty for `file://` reads.
    headers: Vec<(String, String)>,
    /// Raw response body bytes (transparently gunzipped by the client).
    body: Vec<u8>,
    /// Wall-clock milliseconds spent on this fetch (including retries).
    #[pyo3(get)]
    elapsed_ms: f64,
}

#[cfg(feature = "net")]
#[pymethods]
impl FetchResult {
    /// Response headers as a dict with lowercased keys.
    #[getter]
    fn headers(&self) -> std::collections::HashMap<String, String> {
        self.headers.iter().cloned().collect()
    }

    /// Raw response body bytes.
    #[getter]
    fn body<'py>(&self, py: Python<'py>) -> Bound<'py, pyo3::types::PyBytes> {
        pyo3::types::PyBytes::new(py, &self.body)
    }

    fn __repr__(&self) -> String {
        format!(
            "FetchResult(url={:?}, status={}, {} bytes)",
            self.url,
            self.status,
            self.body.len()
        )
    }
}

/// Plain-Rust fetch output built on worker threads (no Python objects there).
#[cfg(feature = "net")]
struct FetchOut {
    url: String,
    status: u16,
    reason: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    elapsed_ms: f64,
}

/// Shared fetch knobs, extracted from Python kwargs with the GIL held.
#[cfg(feature = "net")]
struct FetchOpts {
    timeout: f64,
    connect_timeout: f64,
    verify_tls: bool,
    follow_redirects: bool,
    retries: u32,
    retry_backoff: f64,
    user_agent: String,
    extra_headers: Vec<(String, String)>,
    max_body: u64,
}

/// Upper bound for the user-supplied second-valued knobs (about 31 years):
/// far beyond any sane timeout, but small enough that every downstream
/// `Duration::from_secs_f64` stays well inside its panic-free range.
#[cfg(feature = "net")]
const MAX_FETCH_SECONDS: f64 = 1e9;

/// Validate the user-controlled float knobs at the Python entrypoint, with
/// the GIL held. `timeout` / `connect_timeout` / `retry_backoff` all flow
/// into `Duration::from_secs_f64` (via `build_agent` / `fetch_one`), which
/// panics on negative, NaN, infinite, or absurdly large values -- and a
/// panic in extension code must never be reachable from Python arguments.
#[cfg(feature = "net")]
fn validate_fetch_floats(timeout: f64, connect_timeout: f64, retry_backoff: f64) -> PyResult<()> {
    for (name, v) in [
        ("timeout", timeout),
        ("connect_timeout", connect_timeout),
        ("retry_backoff", retry_backoff),
    ] {
        if !v.is_finite() || !(0.0..=MAX_FETCH_SECONDS).contains(&v) {
            return Err(PyValueError::new_err(format!(
                "{} must be a finite number of seconds in 0..={:e} (got {})",
                name, MAX_FETCH_SECONDS, v
            )));
        }
    }
    Ok(())
}

/// Build the shared ureq Agent for a batch (Send + Sync; shared by
/// reference across the scoped worker threads).
#[cfg(feature = "net")]
fn build_agent(opts: &FetchOpts) -> ureq::Agent {
    let tls = ureq::tls::TlsConfig::builder()
        .disable_verification(!opts.verify_tls)
        .build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .timeout_global(Some(std::time::Duration::from_secs_f64(opts.timeout)))
        .timeout_connect(Some(std::time::Duration::from_secs_f64(
            opts.connect_timeout,
        )))
        .max_redirects(if opts.follow_redirects { 10 } else { 0 })
        .user_agent(opts.user_agent.as_str())
        // pyFF-style callers inspect the status themselves (e.g. fall back to
        // a local copy on non-2xx), so a non-2xx response is a result, not an
        // error.
        .http_status_as_error(false)
        .build()
        .new_agent()
}

/// Fetch one URL (with retries) on a worker thread. `file://` URLs read the
/// local filesystem directly, covering pyFF's exploded directory sources.
#[cfg(feature = "net")]
fn fetch_one(agent: &ureq::Agent, url: &str, opts: &FetchOpts) -> Result<FetchOut, String> {
    let start = std::time::Instant::now();
    if let Some(path) = url.strip_prefix("file://") {
        let body = read_file_url_body(url, path, opts.max_body)?;
        return Ok(FetchOut {
            url: url.to_string(),
            status: 200,
            reason: "OK".to_string(),
            headers: Vec::new(),
            body,
            elapsed_ms: start.elapsed().as_secs_f64() * 1000.0,
        });
    }
    let mut attempt = 0u32;
    loop {
        let result = (|| -> Result<FetchOut, String> {
            let mut req = agent.get(url);
            for (k, v) in &opts.extra_headers {
                req = req.header(k.as_str(), v.as_str());
            }
            let mut resp = req.call().map_err(|e| format!("{}: {}", url, e))?;
            let status = resp.status();
            let headers = resp
                .headers()
                .iter()
                .map(|(k, v)| {
                    (
                        k.as_str().to_ascii_lowercase(),
                        String::from_utf8_lossy(v.as_bytes()).into_owned(),
                    )
                })
                .collect();
            let body = resp
                .body_mut()
                .with_config()
                .limit(opts.max_body)
                .read_to_vec()
                .map_err(|e| format!("{}: {}", url, e))?;
            Ok(FetchOut {
                url: url.to_string(),
                status: status.as_u16(),
                reason: status.canonical_reason().unwrap_or("").to_string(),
                headers,
                body,
                elapsed_ms: start.elapsed().as_secs_f64() * 1000.0,
            })
        })();
        match result {
            Ok(out) => return Ok(out),
            Err(e) if attempt < opts.retries => {
                // Exponential backoff, matching the requests Retry(backoff)
                // curve pyFF used: backoff * 2^attempt seconds. The exponent
                // is clamped and the sleep capped so a large `retries` value
                // can neither overflow the exponentiation nor reach
                // Duration::from_secs_f64 with a non-finite/oversized value
                // (which panics). retry_backoff itself is validated finite
                // and non-negative at the Python entrypoint.
                const MAX_BACKOFF_SECS: f64 = 300.0;
                let factor = 2f64.powi(attempt.min(32) as i32);
                let sleep_secs = (opts.retry_backoff * factor).min(MAX_BACKOFF_SECS);
                std::thread::sleep(std::time::Duration::from_secs_f64(sleep_secs));
                attempt += 1;
                let _ = e;
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(feature = "net")]
fn read_file_url_body(url: &str, path: &str, max_body: u64) -> Result<Vec<u8>, String> {
    use std::io::Read;

    let file = std::fs::File::open(path).map_err(|e| format!("{}: {}", url, e))?;
    let mut body = Vec::new();
    if max_body == u64::MAX {
        let mut reader = file;
        reader
            .read_to_end(&mut body)
            .map_err(|e| format!("{}: {}", url, e))?;
    } else {
        let mut reader = file.take(max_body + 1);
        reader
            .read_to_end(&mut body)
            .map_err(|e| format!("{}: {}", url, e))?;
        if body.len() as u64 > max_body {
            return Err(format!(
                "{}: body exceeds max_body of {} bytes",
                url, max_body
            ));
        }
    }
    Ok(body)
}

/// Run the shared scoped-thread fan-out for a URL batch, entirely detached.
#[cfg(feature = "net")]
fn fetch_batch<R: Send>(
    py: Python<'_>,
    urls: &[String],
    max_threads: Option<usize>,
    opts: &FetchOpts,
    per_item: impl Fn(Result<FetchOut, String>) -> R + Sync,
) -> Vec<R> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let n_items = urls.len();
    // Empty batch: nothing to fetch, so skip the agent build, the GIL detach
    // and the thread::scope setup entirely.
    if n_items == 0 {
        return Vec::new();
    }
    let n_threads = max_threads
        .filter(|&t| t > 0)
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
        })
        .min(n_items);
    let agent = build_agent(opts);
    let results: Vec<std::sync::Mutex<Option<R>>> =
        (0..n_items).map(|_| std::sync::Mutex::new(None)).collect();
    py.detach(|| {
        let next = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..n_threads {
                scope.spawn(|| loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= n_items {
                        break;
                    }
                    // catch_unwind: a panic in the fetch or the caller's
                    // per_item mapping (a bug, not an I/O failure) degrades
                    // to that item's error via per_item's own Err arm instead
                    // of unwinding through thread::scope and taking the whole
                    // batch -- and the calling Python thread -- down.
                    // AssertUnwindSafe is fine: the only shared state (the
                    // result slot) is overwritten wholesale below.
                    let val = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        per_item(fetch_one(&agent, &urls[i], opts))
                    }))
                    .unwrap_or_else(|p| per_item(Err(panic_message(p))));
                    // Tolerate a poisoned slot rather than panicking: poison
                    // only means some thread panicked while holding this
                    // lock, and the Option is replaced wholesale.
                    *results[i]
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(val);
                });
            }
        });
    });
    // Never panic in the wrap-up (this runs attached, on the calling Python
    // thread): tolerate poison, and turn a slot a worker somehow left
    // unfilled into that item's error through the caller's Err mapping.
    // The unfilled case is unreachable now that workers catch panics, but
    // kept as defense in depth.
    results
        .into_iter()
        .map(|slot| {
            slot.into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .unwrap_or_else(|| per_item(Err("worker thread produced no result".to_string())))
        })
        .collect()
}

/// Fetch many URLs concurrently in native threads with the GIL released.
///
/// Returns a list index-aligned with ``urls`` where each slot is either a
/// :class:`FetchResult` or an exception object (not raised) -- a batch never
/// fails wholesale. ``file://`` URLs are read from the local filesystem.
/// Non-2xx HTTP responses are returned as results (check ``.status``), not
/// errors, matching how pyFF inspects statuses itself.
///
/// ``verify_tls=False`` disables TLS certificate verification (pyFF fetches
/// federation metadata this way and verifies XML signatures instead).
///
/// Each response body is buffered fully in memory, capped at
/// ``max_body`` bytes (default 128 MiB -- comfortably above the largest
/// federation metadata aggregates while bounding what an untrusted or
/// misbehaving URL can allocate). A larger body fails with a per-item
/// error; callers who genuinely expect bigger payloads opt in via
/// ``max_body=``.
#[cfg(feature = "net")]
#[pyfunction]
#[pyo3(signature = (urls, *, max_threads=None, timeout=30.0, connect_timeout=10.0, verify_tls=true, follow_redirects=true, retries=0, retry_backoff=0.5, user_agent=None, extra_headers=None, max_body=134_217_728))]
#[allow(clippy::too_many_arguments)]
fn fetch_many(
    py: Python<'_>,
    urls: Vec<String>,
    max_threads: Option<usize>,
    timeout: f64,
    connect_timeout: f64,
    verify_tls: bool,
    follow_redirects: bool,
    retries: u32,
    retry_backoff: f64,
    user_agent: Option<String>,
    extra_headers: Option<std::collections::HashMap<String, String>>,
    max_body: u64,
) -> PyResult<Vec<Py<PyAny>>> {
    validate_fetch_floats(timeout, connect_timeout, retry_backoff)?;
    let opts = FetchOpts {
        timeout,
        connect_timeout,
        verify_tls,
        follow_redirects,
        retries,
        retry_backoff,
        user_agent: user_agent
            .unwrap_or_else(|| format!("pyuppsala/{}", env!("CARGO_PKG_VERSION"))),
        extra_headers: extra_headers
            .map(|h| h.into_iter().collect())
            .unwrap_or_default(),
        max_body,
    };
    let outs = fetch_batch(py, &urls, max_threads, &opts, |r| r);
    outs.into_iter()
        .map(|r| match r {
            Ok(o) => Ok(Py::new(
                py,
                FetchResult {
                    url: o.url,
                    status: o.status,
                    reason: o.reason,
                    headers: o.headers,
                    body: o.body,
                    elapsed_ms: o.elapsed_ms,
                },
            )?
            .into_any()),
            Err(msg) => Ok(PyRuntimeError::new_err(msg).into_value(py).into_any()),
        })
        .collect()
}

/// Fetch many URLs and parse each response as XML, all in native threads
/// with the GIL released (the parse happens on the same worker that fetched,
/// so the response bytes never cross the FFI boundary).
///
/// Returns a list index-aligned with ``urls``: each slot is a
/// ``(FetchResult, Document)`` tuple, or an exception object for a fetch,
/// non-2xx status, or parse failure of that item.
///
/// Bodies are buffered fully in memory and capped at ``max_body`` bytes
/// (default 128 MiB); see :func:`fetch_many` for the rationale and the
/// opt-in for larger payloads.
#[cfg(feature = "net")]
#[pyfunction]
#[pyo3(signature = (urls, *, max_threads=None, timeout=30.0, connect_timeout=10.0, verify_tls=true, follow_redirects=true, retries=0, retry_backoff=0.5, user_agent=None, extra_headers=None, max_body=134_217_728, max_depth=None, max_entity_expansion=None, namespace_aware=None, forbid_dtd=None, forbid_entities=None))]
#[allow(clippy::too_many_arguments)]
fn fetch_and_parse_many(
    py: Python<'_>,
    urls: Vec<String>,
    max_threads: Option<usize>,
    timeout: f64,
    connect_timeout: f64,
    verify_tls: bool,
    follow_redirects: bool,
    retries: u32,
    retry_backoff: f64,
    user_agent: Option<String>,
    extra_headers: Option<std::collections::HashMap<String, String>>,
    max_body: u64,
    max_depth: Option<u32>,
    max_entity_expansion: Option<usize>,
    namespace_aware: Option<bool>,
    forbid_dtd: Option<bool>,
    forbid_entities: Option<bool>,
) -> PyResult<Vec<Py<PyAny>>> {
    validate_fetch_floats(timeout, connect_timeout, retry_backoff)?;
    let opts = FetchOpts {
        timeout,
        connect_timeout,
        verify_tls,
        follow_redirects,
        retries,
        retry_backoff,
        user_agent: user_agent
            .unwrap_or_else(|| format!("pyuppsala/{}", env!("CARGO_PKG_VERSION"))),
        extra_headers: extra_headers
            .map(|h| h.into_iter().collect())
            .unwrap_or_default(),
        max_body,
    };
    // Fetch AND parse inside the worker: the response bytes stay in Rust.
    // Errors are plain strings (PyErr construction is deferred to the
    // attached wrap-up below).
    let outs = fetch_batch(py, &urls, max_threads, &opts, |r| {
        r.and_then(|o| {
            if !(200..300).contains(&o.status) {
                return Err(format!("{}: HTTP status {}", o.url, o.status));
            }
            let parser = build_parser(
                max_depth,
                max_entity_expansion,
                namespace_aware,
                forbid_dtd,
                forbid_entities,
            );
            // Plain-string errors only in this detached worker: the GIL-free
            // decoder and XmlError's Display are pure Rust, so no PyErr is ever
            // constructed off the GIL (that would touch the Python C-API).
            // Keep the decoder's detailed message (invalid UTF-8 vs
            // odd-length UTF-16, etc.) -- per-item failures are much easier
            // to debug with the real cause attached to the URL.
            let input = decode_xml_bytes_raw(&o.body).map_err(|e| format!("{}: {}", o.url, e))?;
            let owned = OwnedDoc::try_parse(input, |s| parser.parse(s))
                .map_err(|(e, _input)| format!("{}: {}", o.url, e))?;
            Ok((o, owned))
        })
    });
    outs.into_iter()
        .map(|r| match r {
            Ok((o, dwi)) => {
                let fr = Py::new(
                    py,
                    FetchResult {
                        url: o.url,
                        status: o.status,
                        reason: o.reason,
                        headers: o.headers,
                        body: o.body,
                        elapsed_ms: o.elapsed_ms,
                    },
                )?;
                let doc = Py::new(
                    py,
                    Document {
                        inner: Arc::new(DocLock::new(dwi)),
                    },
                )?;
                Ok((fr, doc).into_pyobject(py)?.into_any().unbind())
            }
            Err(msg) => Ok(PyRuntimeError::new_err(msg).into_value(py).into_any()),
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn build_parser(
    max_depth: Option<u32>,
    max_entity_expansion: Option<usize>,
    namespace_aware: Option<bool>,
    forbid_dtd: Option<bool>,
    forbid_entities: Option<bool>,
) -> UParser {
    let mut parser = match namespace_aware {
        Some(false) => UParser::with_namespace_aware(false),
        _ => UParser::new(),
    };
    if let Some(d) = max_depth {
        parser = parser.with_max_depth(d);
    }
    if let Some(b) = max_entity_expansion {
        parser = parser.with_max_entity_expansion(b);
    }
    if let Some(true) = forbid_dtd {
        parser = parser.with_forbid_dtd(true);
    }
    if let Some(true) = forbid_entities {
        parser = parser.with_forbid_entities(true);
    }
    parser
}

#[cfg(feature = "net")]
fn decode_xml_bytes_raw(data: &[u8]) -> Result<String, String> {
    if data.len() < 2 {
        return decode_utf8_raw(data);
    }
    if data[0] == 0xFF && data[1] == 0xFE {
        return fast::decode_utf16_raw(&data[2..], false);
    }
    if data[0] == 0xFE && data[1] == 0xFF {
        return fast::decode_utf16_raw(&data[2..], true);
    }
    if data.len() >= 3 && data[0] == 0xEF && data[1] == 0xBB && data[2] == 0xBF {
        return decode_utf8_raw(&data[3..]);
    }
    if data[0] == 0x00 && data[1] == 0x3C {
        return fast::decode_utf16_raw(data, true);
    }
    if data[0] == 0x3C && data[1] == 0x00 {
        return fast::decode_utf16_raw(data, false);
    }
    decode_utf8_raw(data)
}

#[cfg(feature = "net")]
fn decode_utf8_raw(bytes: &[u8]) -> Result<String, String> {
    fast::validate_utf8_fast(bytes).map_err(|e| format!("1:1: Invalid UTF-8: {}", e))?;
    // SAFETY: `validate_utf8_fast` verified UTF-8.
    Ok(unsafe { std::str::from_utf8_unchecked(bytes) }.to_owned())
}

thread_local! {
    /// Reused serialization byte buffer (avoids per-call mmap/page-faults).
    static SERIALIZE_SCRATCH_BYTES: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Scratch capacity above which the buffer is dropped after use, so one huge
/// document does not pin memory for the thread's lifetime.
const SERIALIZE_SCRATCH_KEEP: usize = 64 << 20;

fn release_scratch_bytes(buf: &mut Vec<u8>) {
    if buf.capacity() > SERIALIZE_SCRATCH_KEEP {
        *buf = Vec::new();
    }
}

impl Node {
    /// Serialize this node standalone into `SERIALIZE_SCRATCH_BYTES` using the
    /// single-pass compact byte serializer (with optional inline ASCII charrefs).
    fn serialize_standalone_bytes_into_scratch(
        &self,
        py: Python<'_>,
        opts: &XmlWriteOptions,
        ascii: bool,
    ) -> PyResult<()> {
        let detached = DocLock::enter_detached(&self.doc, py)?;
        let id = self.id;
        py.detach(move || {
            let guard = detached.try_read()?;
            SERIALIZE_SCRATCH_BYTES.with(|cell| {
                let mut buf = cell.borrow_mut();
                buf.clear();
                guard
                    .doc()
                    .write_node_standalone_bytes(id, opts, ascii, &mut buf);
            });
            Ok(())
        })
        .map_err(lock_err_to_pyerr)
    }
}

/// Active default namespace URI inherited by `id` (including `id`'s own declaration),
/// or `None` if no non-empty default namespace is in scope.
fn inherited_default_ns_of<'d>(doc: &'d UDocument<'_>, id: NodeId) -> Option<&'d str> {
    let mut cur = Some(id);
    while let Some(nid) = cur {
        if doc.node_kind_tag_of(nid) != Some(NodeKindTag::Element) {
            break;
        }
        let mut found: Option<&'d str> = None;
        doc.for_each_ns_decl(nid, |p, u| {
            if p.is_empty() {
                found = Some(u);
            }
        });
        if let Some(uri) = found {
            return if uri.is_empty() { None } else { Some(uri) };
        }
        cur = doc.parent(nid);
    }
    None
}

/// Does any element in `root`'s subtree carry a bare name (no prefix and no
/// namespace) while a non-empty default namespace is in effect?
fn has_bare_name_under_default_ns_doc(
    doc: &UDocument<'_>,
    root: NodeId,
    inherited_default: Option<&str>,
) -> bool {
    let initial = inherited_default.filter(|s| !s.is_empty());
    if !doc.can_have_bare_name_under_default_ns() && initial.is_none() {
        return false;
    }
    let mut stack: Vec<(NodeId, Option<&str>)> = vec![(root, initial)];
    while let Some((id, mut default_ns)) = stack.pop() {
        let Some((ns, pfx, _local)) = doc.element_qname_parts(id) else {
            continue;
        };
        doc.for_each_ns_decl(id, |p, u| {
            if p.is_empty() {
                default_ns = if u.is_empty() { None } else { Some(u) };
            }
        });
        if default_ns.is_some() && pfx.is_none() && ns.is_none() {
            return true;
        }
        let mut child = doc.first_child(id);
        while let Some(cid) = child {
            if doc.node_kind_tag_of(cid) == Some(NodeKindTag::Element) {
                stack.push((cid, default_ns));
            }
            child = doc.next_sibling(cid);
        }
    }
    false
}

fn make_write_options(
    indent: Option<&str>,
    expand_empty_elements: bool,
    include_doctype: bool,
) -> XmlWriteOptions {
    let mut opts = match indent {
        Some(s) => XmlWriteOptions::pretty(s),
        None => XmlWriteOptions::compact(),
    };
    if expand_empty_elements {
        opts = opts.with_expand_empty_elements(true);
    }
    if include_doctype {
        // Opt-in serialization of the preserved `<!DOCTYPE ...>` declaration.
        // Disabled by default so a parsed DTD is not handed to downstream
        // processors unless the caller deliberately opts into round-tripping.
        opts = opts.with_doctype(true);
    }
    opts
}

// ---------------------------------------------------------------------------
// Module definition
// ---------------------------------------------------------------------------

/// pyuppsala - Python bindings for the Uppsala XML library.
///
/// A zero-dependency XML library providing:
/// - XML 1.0 parsing and well-formedness checking
/// - Namespace-aware DOM with tree mutation
/// - XPath 1.0 evaluation
/// - XSD validation
/// - XSD regex pattern matching
#[pymodule]
fn _pyuppsala(m: &Bound<'_, PyModule>) -> PyResult<()> {
    // Classes
    m.add_class::<Document>()?;
    m.add_class::<Node>()?;
    m.add_class::<ElementBase>()?;
    m.add("_ElementBase", m.py().get_type::<ElementBase>())?;
    m.add_class::<DocHolderBase>()?;
    m.add_class::<EmptyIterator>()?;
    m.add_class::<IterParse>()?;
    m.add_class::<QName>()?;
    m.add_class::<Attribute>()?;
    m.add_class::<XPathEvaluator>()?;
    m.add_class::<XsdValidator>()?;
    m.add_class::<ValidationErrorPy>()?;
    m.add_class::<XmlWriter>()?;
    m.add_class::<XsdRegex>()?;
    m.add_class::<Xslt>()?;
    m.add_class::<XsltStringParam>()?;

    // Functions
    m.add_function(wrap_pyfunction!(parse, m)?)?;
    m.add_function(wrap_pyfunction!(parse_bytes, m)?)?;
    m.add_function(wrap_pyfunction!(parse_many, m)?)?;
    m.add_function(wrap_pyfunction!(etree_fromstring, m)?)?;
    m.add_function(wrap_pyfunction!(etree_fromstring_many, m)?)?;
    m.add_function(wrap_pyfunction!(etree_create_element, m)?)?;
    m.add_function(wrap_pyfunction!(etree_create_element_with_nsmap, m)?)?;
    m.add_function(wrap_pyfunction!(etree_cleanup_namespaces, m)?)?;
    m.add_function(wrap_pyfunction!(etree_tostring, m)?)?;
    m.add_function(wrap_pyfunction!(etree_write_file, m)?)?;
    m.add_function(wrap_pyfunction!(iterparse_text, m)?)?;
    m.add_function(wrap_pyfunction!(iterparse_bytes, m)?)?;
    #[cfg(feature = "net")]
    {
        m.add_class::<FetchResult>()?;
        m.add_function(wrap_pyfunction!(fetch_many, m)?)?;
        m.add_function(wrap_pyfunction!(fetch_and_parse_many, m)?)?;
    }
    m.add_function(wrap_pyfunction!(_register_element_helpers, m)?)?;
    m.add_function(wrap_pyfunction!(_register_element_cold_methods, m)?)?;
    m.add_function(wrap_pyfunction!(_register_etree_exceptions, m)?)?;
    m.add_function(wrap_pyfunction!(_register_element_type, m)?)?;

    // Default resource-limit constants (uppsala 0.4.0 / 0.5.0 hardening)
    m.add("DEFAULT_MAX_DEPTH", DEFAULT_MAX_DEPTH)?;
    m.add("DEFAULT_MAX_ENTITY_EXPANSION", DEFAULT_MAX_ENTITY_EXPANSION)?;
    // Entity-nesting cap added in uppsala 0.5.0 (enforced internally; no builder).
    m.add("DEFAULT_MAX_ENTITY_DEPTH", DEFAULT_MAX_ENTITY_DEPTH)?;
    m.add(
        "DEFAULT_MAX_XPATH_DEPTH",
        uppsala::xpath::DEFAULT_MAX_XPATH_DEPTH,
    )?;
    // Per-evaluation XPath node-visit budget added in uppsala 0.5.0.
    m.add(
        "DEFAULT_MAX_XPATH_NODE_VISITS",
        uppsala::xpath::DEFAULT_MAX_XPATH_NODE_VISITS,
    )?;
    m.add(
        "DEFAULT_MAX_REGEX_GROUP_DEPTH",
        uppsala::xsd_regex::DEFAULT_MAX_REGEX_GROUP_DEPTH,
    )?;
    m.add(
        "DEFAULT_MAX_REGEX_STEPS",
        uppsala::xsd_regex::DEFAULT_MAX_REGEX_STEPS,
    )?;
    // XSLT template-activation recursion cap (uppsala XSLT 1.0 engine).
    m.add(
        "DEFAULT_MAX_XSLT_DEPTH",
        uppsala::xslt::DEFAULT_MAX_XSLT_DEPTH,
    )?;

    // Exceptions
    m.add("XmlParseError", m.py().get_type::<XmlParseError>())?;
    m.add(
        "XmlWellFormednessError",
        m.py().get_type::<XmlWellFormednessError>(),
    )?;
    m.add("XmlNamespaceError", m.py().get_type::<XmlNamespaceError>())?;
    m.add("XPathError", m.py().get_type::<XPathError>())?;
    m.add(
        "XsdValidationError",
        m.py().get_type::<XsdValidationError>(),
    )?;

    Ok(())
}
