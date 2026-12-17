# Changelog

## 0.13.3 [2026-12-17]

### Added

- Add `etree.cleanup_namespaces(tree_or_element, top_nsmap=None, keep_ns_prefixes=None)`
  backed by a GIL-released native implementation (`etree_cleanup_namespaces`) on
  Uppsala's `CompactTree` and `Mutable` DOMs to consolidate descendant prefixes
  onto in-scope ancestor/`top_nsmap` bindings and prune unused or redundant
  namespace declarations in place.
- Add `Document.cleanup_namespaces(root=None, top_nsmap=None, keep_ns_prefixes=None)`
  and `Document.remove_namespace_declaration(node, prefix=None)` on the low-level
  `Document` API.

### Changed

- Upgrade the `uppsala` dependency from `0.12.3` to `0.12.4` (adds native
  `Document::cleanup_namespaces`, `Document::remove_namespace_declaration`, and
  redundant inherited-namespace filtering during compact subtree imports).

## 0.13.2 [2026-12-15]

### Added

- Add `etree.write_file()` backed by Uppsala's bounded streaming writer
  (`Document::write_node_standalone_to_writer`) to serialize compact UTF-8/ASCII
  trees directly to disk without large intermediate `bytes` allocations.
- Add native bulk-aggregation and inspection helpers on `etree._Element`:
  `extend_copies()`, `clone_matching_elements()`, `fast_has_any_match()`, and
  `all_namespace_uris()`.
- Add `lenient` and `enforce_qname_length_facets` keyword arguments to
  `XsdValidator()` and `XsdValidator.from_file()` (wired from
  `etree.XMLSchema(lenient=...)` via Uppsala's `XsdOptions`) so datatype rules
  apply during schema construction as well as instance validation.

### Performance

- Re-architect the native `etree` binding around Uppsala's compact flat-arena
  DOM and x86_64 fast paths (see ADR 0007):
  - Zero-copy immutable Python `bytes`/`str` backing (`InputBacking`) with
    GIL-free runtime-dispatched AVX2 UTF-8 validation (`src/fast.rs`) and
    single-call native `etree_fromstring`, `etree_fromstring_many`, and
    `etree_create_element` entry points.
  - Compact-backed `etree.Element(tag, attrib=..., nsmap=..., **extra)`
    construction (`etree_create_element_with_nsmap`) and compact-DOM
    attribute edits (`set_attribute_compact` / `remove_attribute_compact`).
  - Bulk pre-reserved compact subtree imports with `CompactImportCache` in
    `_Element.extend_copies()` and wave-parallel compact serialization via
    Uppsala 0.12.3.
  - GIL-aware `DocLock<T>` replacing `Mutex` on uncontended GIL paths while
    preserving full atomic reader/writer locking during `py.detach`.
  - Frozen, freelist-pooled native `_Element`, `_DocHolderBase`,
    `ProxyChildIterator`, `ProxyDescendantIterator` (adaptive `1 -> 16 -> 128`
    batching), and singleton `_EmptyIterator`, with a zero-weakref identity
    proxy cache, open-addressed tag interning, and cached parent `nsmap`.
  - Zero-alloc native ElementPath fast path for common `find`/`findall`/`findtext`
    queries, direct `_Element` proxy XPath evaluation with cached evaluators,
    single-pass compact byte `etree_tostring`, and O(1) Copy-on-Write
    standalone `deepcopy` with compact-to-compact `append`.
- Skip redundant write-locked tree traversals in `postprocess_parse_options`
  using Uppsala's O(1) `has_any_misc_kind` check (cutting 94 MB `etree.fromstring`
  parse time by ~4× and preserving unmutated document state).
- Use `Document::import_subtree_prepend` in `_prepend_fragment_xml` so
  prepending a fragment stays in `CompactTree` (~0.04 ms vs ~169 ms on 94 MB
  SAML aggregates).
- Add plain-Python streaming C14N and signature-inspection hooks
  (`Document._stream_c14n`, `Document._inspect_enveloped_signature`,
  `Document._raw_source_bytes`) so sibling libraries can canonicalize and
  verify live documents without whole-document serialization or `PyCapsule`
  FFI coupling.

### Fixed

- Rebuild the pre-order DFS continuation stack when a `CompactTree` document
  is mutated mid-iteration inside `Element.iter()`, fixing premature iterator
  termination after mutations such as `elt.text = None`.

### Changed

- Update Uppsala to 0.12.3 (adds `XsdOptions` / `from_schema_with_options`,
  compact attribute edits, `CompactImportCache`, streaming standalone writer,
  parallel compact serialization and sibling XSD validation, XSD union/assertion
  support, ignoring subsequent duplicate `xs:import` hints, and XML/XPath/XSD
  conformance fixes).
- Lock CI/release wheel builds to `Cargo.lock` (`--locked`) with explicit
  max-optimization release profile (`opt-level = 3`, `lto = "fat"`,
  `codegen-units = 1`, `strip = true`).

## 0.13.1 [2026-11-09]

### Fixed

- Update Uppsala to 0.12.1 to preserve attribute namespaces in XSLT output,
  including copied attributes whose namespace declarations were on omitted
  source ancestors. This fixes result reparsing through `getroot()`
  ([#36](https://github.com/kushaldas/pyuppsala/issues/36)).

## 0.13.0 [2026-10-12]

### Changed

- ``etree.XMLSchema.validate()``, ``assertValid()``, ``assert_()`` and
  ``__call__`` now validate the DOM natively through
  ``XsdValidator.validate_node()`` (no serialization and reparse, GIL
  released, subtree isolation and inherited namespaces preserved). The
  serialized path remains available as ``validate_serialized()`` and is used
  automatically for validator objects that only expose ``validate_str``.
  ``experimental_validate`` / ``experimental_assertValid`` /
  ``experimental_validate_node`` are kept as aliases.
- Cross-document ``append``/``extend``/``insert`` and ``copy.deepcopy`` now
  redeclare inherited namespaces natively inside ``Document.import_subtree``
  (``inherit_ns=True``) instead of a Python ancestor loop issuing one native
  call per declaration. Output is byte-identical.

### Added

- ``Document.to_xml_bytes_with_options()`` returns the serialized document as
  UTF-8 ``bytes`` with a single copy out of the native buffer.
- ``Document._prepend_fragment_xml(xml)`` inserts a parsed element fragment
  as the first child of the document element without touching the rest of
  the tree; sibling extensions (pybergshamra) use it to splice in a computed
  ``<ds:Signature>`` instead of replacing the whole document.
- ``_Element.fast_collect_text(tag)`` collects the stripped leading text of
  matching descendants in one native pass.

## 0.12.0 [2026-10-09]

### Added

- Added opt-in ``XsdValidator.experimental_validate_node()``,
  ``etree.XMLSchema.experimental_validate()``, and
  ``etree.XMLSchema.experimental_assertValid()`` APIs for native DOM validation
  without XML serialization and reparsing. Validation releases the GIL,
  preserves inherited namespaces and subtree isolation, and does not mutate
  the source tree. These experimental APIs may change; established validation
  APIs retain their serialization-based behavior.

### Changed

- ``tostring()`` serializes straight to ``bytes`` in Rust for the default
  ASCII output and for UTF-8 (``Node.to_xml_bytes_standalone``), writing
  non-ASCII characters as decimal character references exactly as
  ``str.encode("ascii", "xmlcharrefreplace")`` did, and splices inherited
  namespace declarations into a sub-element's start tag natively
  (``Node.to_xml_standalone``). The default-namespace copy decision
  (``Node.has_bare_name_under_default_namespace``) is a native pointer walk
  instead of a Python tree walk, and serialization reuses a per-thread buffer.
  Whole-aggregate ``tostring`` of the 7 MB SWAMID fixture drops from ~151 ms to
  ~37 ms on the laptop (lxml: ~37 ms); per-entity ``tostring`` from ~79 ms to
  ~42 ms (lxml: ~42 ms). Output bytes are unchanged.
- ``etree.XPath`` objects keep one native evaluator, so repeated calls hit
  uppsala's compiled-expression cache (cheap expressions 6.7 us to 2.5 us per
  call); the evaluator is rebuilt if ``MAX_XPATH_NODE_VISITS`` changes.
  Together with uppsala's fused ``//`` evaluation (uppsala ADR 0020),
  ``//md:EntityDescriptor/@entityID`` over the aggregate drops from ~23 ms to
  ~5 ms (lxml: ~7 ms).
- Build against uppsala 0.12.0 from crates.io (ADR 0019: DOM parsing no
  longer goes through pull events, restoring the pre-0.9.0 parse speed; ADR
  0020: fused ``//`` evaluation). Whole-aggregate parse of the 7 MB SWAMID
  fixture is 25-35% faster than with 0.11.0 on the pyFF server.
- Added ``just bench-lxml``, ``just bench-xpath``, and ``just bench-parallel``
  recipes and ``benchmarks/xpath_pattern.py`` (compiled-XPath reuse versus
  per-call compilation). ``benchmarks/etree_bench.py`` now raises the XPath
  node-visit budget for the trusted aggregate so the ``xpath_ns`` row measures
  instead of aborting.

### Fixed

- Match etree serialization's effective default namespaces during experimental
  native validation, including bare element names and explicit namespace resets.
  Apply namespace adjustments to a temporary copy while retaining direct
  validation for document roots that need no adjustment.
- Report the established missing-root ``AssertionError`` when experimental
  validation receives an empty ``ElementTree``.

## 0.11.1 [2026-10-07]

### Added

- Added invocation-local parameters to ``Xslt.transform()`` and
  ``Xslt.transform_document()`` through ``parameters`` and
  ``string_parameters`` mappings, with ``Xslt.strparam()`` for literal values.
- Added keyword parameters to ``etree.XSLT`` calls, accepting XPath expression
  strings, compiled ``XPath`` objects, and ``XSLT.strparam()`` literal values.
  XPath result types, including node sets, are preserved. Parameter values
  remain isolated across repeated and concurrent transformation calls.
- Added parameter and pyFF stylesheet regression tests, with lxml installed
  in CI and release wheel test environments for differential checks.
- Added ``etree.XMLSchema.assert_()``, which raises ``AssertionError`` for an
  invalid document, alongside ``assertValid()``, which raises
  ``DocumentInvalid``.

### Changed

- Updated Uppsala from 0.10.1 to 0.11.0 on crates.io.
- ``etree.XSLT.strparam()`` now returns an opaque literal parameter token
  instead of an XPath-quoted string. Pass the token directly to the transform;
  pass ordinary strings only when XPath expression evaluation is intended.
- ``etree.XMLParser(recover=True)`` now emits a ``UserWarning`` and parses
  strictly instead of raising ``NotImplementedError``. Malformed input still
  raises ``XMLSyntaxError`` because Uppsala does not provide recovery parsing.

### Fixed

- Support the implicit reserved ``xml`` namespace in XPath and XSLT match
  patterns, including pyFF's ``tidy.xsl`` and ``eidas-cleanup.xsl`` cleanup of
  ``xml:id`` and ``xml:base`` attributes. Caller namespace overrides cannot
  rebind the reserved prefix.
- Preserve literal publisher values containing quotes, markup characters,
  and Unicode when supplied to pyFF's ``pubinfo.xsl`` stylesheet.
- Preserve default namespace declarations when constructing bare-tag trees with
  ``nsmap={None: uri}``, including existing and subsequently attached
  descendants. Serialize ``element.set("xmlns", uri)`` and
  ``element.set("xmlns:<prefix>", uri)`` as namespace declarations rather than
  sanitized ``xmlns_`` attributes.
- Validate KML content models containing an optional ``xs:choice`` followed by
  substitution-group members, so valid children such as ``Placemark`` are no
  longer rejected as unmatched choice alternatives.

## 0.11.0 [2026-09-02]

### Added

- Added an internal owned-XML document replacement hook for sibling Python
  extensions. Replacement imports the parsed tree into the existing arena,
  preserving the document element id for live root views while detaching old
  descendant handles.

### Changed

- Updated ``uppsala`` 0.9.0 -> 0.10.1.
- Removed the separately published ``pyuppsala-interop`` crate and the native
  document capsule. The zero-copy ``OwnedDoc`` implementation now lives
  inside pyuppsala, and sibling extensions exchange owned XML strings instead
  of dereferencing Rust data owned by another shared library.

### Fixed

- Removed the cross-extension Rust DOM access that could call code or drop
  values after the producing shared library had been unloaded, causing
  downstream segmentation faults.


## 0.10.0 [2026-08-01]

### Added

- Added the internal ``_bergshamra_document_capsule()`` document handle for
  native extension consumers that operate directly on the existing Uppsala
  DOM.
- Added the separately publishable ``pyuppsala-interop`` crate containing the
  versioned capsule payload and shared document ownership types
  (``pyuppsala-interop`` 0.2.0 on crates.io).
- Added ``XSLT.transform_document()`` and an automatic etree fast path: when
  the transform input is the document's root element, the stylesheet runs over
  the live DOM, skipping one full serialization and one full re-parse per
  transform (ADR 0004).
- Added ``etree.native_document()``, the bridge from an etree element/tree to
  the owning native ``Document`` for extensions that operate on the live DOM.

### Changed

- **Zero-copy retained-input documents** (ADR 0003): parsing no longer calls
  ``into_static()``; the decoded input string becomes the document's backing
  storage and node data borrows from it. On an 83 MB eduGAIN aggregate this
  cuts parse retained memory from +342 MiB to +178 MiB, removes the transient
  double-arena peak, and lowers whole-lifecycle peak memory by roughly 14%.
- ``Document.discard_input()`` is now a documented no-op: the input buffer is
  the document's backing storage and cannot be freed while the document is
  alive. Unlike older releases, ``input_text`` and ``Node.source`` keep
  working after the call.
- The native document-handle capsule ABI moved to v2
  (``pyuppsala.document_handle.v2``); extension consumers must build against
  ``pyuppsala-interop`` 0.2.0.
- Declared Rust 1.77 as the minimum supported Rust version (MSRV) for both
  ``pyuppsala`` and ``pyuppsala-interop``.

### Fixed

- Fixed ``etree.XMLSchema(file=...)`` loading mutually importing schemas by
  preserving the root schema file identity for native composition-cycle
  detection, including when its directory is passed explicitly as
  ``base_path``.


## 0.9.0

Built against the uppsala 0.9.0 release from crates.io.

### Added

- **Native `etree.iterparse()`** backed by Uppsala pull-parser events. The
  compatibility wrapper yields lxml-style `(event, element)` pairs for start,
  end, comment, PI, start-ns, and end-ns events.
- **Native etree bulk scan helpers**: `_Element.fast_has()` and
  `_Element.fast_collect_grouped_text()`, complementing the existing
  `fast_count()`, `fast_sum_int_attr()`, and `fast_collect_attr()` helpers.
  These methods keep fixed-shape scans in Rust and avoid materializing a Python
  proxy for every matching descendant.

### Changed

- **`XMLParser(compact=True)` now discards retained source text** after etree
  parse-time cleanup, lowering memory use for long-lived lxml-compatible trees.
  Pass `compact=False` when source-inspection helpers must retain the decoded
  input buffer.
- **`copy.deepcopy(element)` now imports the subtree natively** into a fresh
  document and copies inherited namespace declarations instead of serializing
  and reparsing.
- **`Element.clear(keep_tail=...)` now preserves tail text when requested**,
  matching the lxml-compatible clear semantics.
- **`Element.clear()` keeps detached child payloads intact** when callers still
  hold references, matching lxml/ElementTree behavior. Because the native DOM is
  arena-backed, clearing unlinks those subtrees but does not scrub their text or
  attributes for memory reclamation until the owning document is dropped.

## 0.8.0

Performance + feature release, built against uppsala 0.8. (An interim 0.7.2
was never published; its changes ship here.)

### Added

- **`parse_many(items, *, max_threads=None, ...)`** and
  **`etree.fromstring_many(texts, ...)`**: parse a batch of documents in
  parallel across native threads, the whole batch under one GIL release. The
  result list is index-aligned with the input; a failed item comes back as an
  exception *object* in its slot (not raised), so one bad document never
  discards the rest of the batch.
- **`fetch_many(urls, ...)`** and **`fetch_and_parse_many(urls, ...)`**:
  concurrent native HTTP(S) / `file://` fetching (ureq + rustls) with retries
  and exponential backoff; non-2xx responses are returned as results, not
  errors. `fetch_and_parse_many` parses each response on the worker that
  fetched it, so the body bytes never cross the FFI boundary. Results come
  back as **`FetchResult`** objects (`url`, `status`, `reason`, `headers`,
  `body`, `elapsed_ms`). Response bodies are buffered in memory and capped at
  `max_body` bytes (default 128 MiB; larger bodies fail per item, pass a
  bigger `max_body` to opt in). Gated behind the default-on `net` cargo
  feature: a
  `maturin build --no-default-features` extension is network-free and lacks
  these symbols; check `pyuppsala._HAS_NET`.
- **`etree` slice assignment** (`el[i:j] = iterable`, `el[:] = iterable`,
  extended slices). Matches lxml/ElementTree: the selected children are removed
  and the new elements spliced in, with elements already in the tree *moved*
  (so `el[:] = sorted(el, key=...)` reorders in place, which pyFF's `sort` pipe
  relies on) and elements from another document deep-copied in. Each element
  keeps its own tail. Previously slice assignment raised `NotImplementedError`.

### Changed

- **The GIL is released during heavy native operations** -- parsing (`parse`,
  `parse_bytes`, `Document(...)`, `Document.from_bytes`), whole-document
  serialization, XSD validation, and XSLT application -- so other Python
  threads make real progress while Rust works.
- **The `etree` object model moved into Rust.** Elements are identity-stable
  proxies served from a native per-document cache, traversal (`iter`,
  `getparent`, child access) and `.tag` reads run without a Python frame, and
  tag strings are interned per document (equal tags compare by pointer
  identity). See PERFORMANCE.md for per-operation numbers vs lxml.

### Fixed

- **Security: escaped inherited namespace URI values during sub-element
  serialization.** Serializing a descendant element now escapes namespace URI
  text before synthesizing inherited `xmlns` declarations, so a URI containing
  an entity-decoded quote cannot break out of the namespace attribute and
  inject a new attribute into the standalone fragment.
- **Security: `file://` fetches now enforce `max_body`.** The native
  `fetch_many()` and `fetch_and_parse_many()` helpers no longer read local
  files without applying the caller's body-size cap; oversized local files now
  fail as per-item errors, matching oversized HTTP responses.
- **Security: XInclude local file reads are now sandboxed and size-limited.**
  Local `href` targets must remain within the including document's base
  directory after symlink resolution, and every XInclude target is capped before
  buffering so attacker-controlled XML cannot include arbitrary or oversized
  local files.
- **Security: `etree` XPath now keeps the native node-visit cap by default.**
  The lxml-compatible `.xpath()`, `XPath`, and `XPathEvaluator` facades now use
  `DEFAULT_MAX_XPATH_NODE_VISITS` instead of an effectively unbounded budget, so
  broad XPath traversals over adversarial documents fail with `XPathEvalError`
  unless trusted callers explicitly raise `etree.MAX_XPATH_NODE_VISITS`.
- **Security: same-document mutators now reject foreign node handles.** The
  native binding validates node arguments for `append_child()`, `insert_before()`,
  `insert_after()`, `remove_child()`, `replace_child()`, `detach()`, and
  `set_namespace_declaration()` before using their document-scoped node ids,
  preventing cross-document same-id confusion from mutating the wrong document.
- **Security: `XPathEvaluator` now rejects foreign context nodes.** The native
  binding validates an explicit context node belongs to the queried document
  before using its document-scoped node id for `evaluate()` or `select()`.
- **`etree` now rejects XML-incompatible strings at the API boundary**
  (lxml parity): setting text/tails, attribute values, comment/PI content,
  or namespace URIs (Clark keys, QNames, `nsmap`) containing NUL, C0 control
  characters other than tab/newline/carriage return, lone surrogates, or
  U+FFFE/U+FFFF raises `ValueError` with lxml's message. Previously such
  strings were stored raw while the serializer (and the subtree-copy path)
  sanitized them to U+FFFD, so the DOM and its own output disagreed; found
  by `dom_mutate_fuzzer` as a round-trip break where a control character in
  a namespace URI led to two prefixes for the "same" URI and a
  duplicate-attribute parse error on reparse of pyuppsala's own output.
- **Performance regression in cross-document `append`/`deepcopy`.** The
  dead-weakref sweep added to `etree._repoint_subtree` in 0.7.0 ran on every
  recursive step of the lock-step subtree walk, making it
  O(proxies x subtree-size). When the source document held many live element
  proxies (e.g. pyFF aggregation, which walks the whole input tree before
  moving entities into the aggregate), repeated `append`/`deepcopy` degraded to
  an effectively-hung quadratic walk. The sweep now runs once at entry and the
  recursive walk is back to O(subtree) with an O(1) fast-path per node. Node
  identity across moves is unchanged (still gated by the lxml-differential
  tests).


## 0.7.1

Built against uppsala 0.7.1, a security/hardening release. All of its changes
are enforced transparently by uppsala's defaults, so there is no pyuppsala API
change:

- XSD validation fails closed for unresolved element references, compares
  expanded names for namespace-sensitive attributes and strict wildcards, and
  rejects `xs:unique`/`xs:key`/`xs:keyref` fields selecting more than one node.
- Stricter XSD datatype/facet validation for hostile inputs (instant-based
  date/time facet comparison, no date/time normalization of non-temporal
  enumerations, rejection of malformed negative dates and invalid pattern
  facets, `xs:QName` rejecting unbound prefixes).
- DTD content-model parsing observes the parser nesting-depth limit.
- XSLT-generated comments/PIs reject markup-breaking content, and opt-in EXSLT
  `str:padding()` is capped against attacker-selected output allocation.


## 0.7.0

Built against uppsala 0.7.0, which adds an XSLT 1.0 engine. Highlights:

### Added

- `etree.XSLT` / `_XSLTResultTree` -- XSLT 1.0 transforms via uppsala's engine.
- XInclude processing (`xi:include`, `parse="xml"`/`"text"`, `encoding`,
  `fallback`), with a bounded remote-fetch timeout. Remote `http(s)`/`ftp`
  fetches are opt-in via `xinclude(network_access=True)` (off by default, like
  lxml's `no_network`).
- Native `_ElementBase` fast paths (tag/text/tail/nsmap/len/iter), a native
  descendant iterator, and `import_subtree` for faster cross-document copies.
- `XsdValidator.set_lenient` for libxml2/lxml-compatible built-in datatype
  validation, also exposed as `etree.XMLSchema(..., lenient=True)`.

### Fixed

- `DocumentInvalid.error_log` is now per-instance instead of a shared
  class-level list.


## 0.6.0

Built against uppsala 0.6.0, which brings the SIMD / lookup-table byte-scanning
and `try_reserve` arena pre-allocation parser performance work — pyuppsala
inherits these transparently through the dependency upgrade.

### Build

- The release profile now uses fat LTO and a single codegen unit
  (`[profile.release] lto = "fat"`, `codegen-units = 1`). Since the cdylib is the
  final compiled artifact, this lets uppsala's hot scanning loops inline across
  the crate boundary into pyuppsala's call sites.


## 0.5.1

First released version of the 0.5.x line (0.5.0 was never published). Built
against uppsala 0.5.1.

### Breaking Changes

#### `Node.remove_attribute` now matches on `(local name, namespace)`

`Node.remove_attribute(name, namespace_uri=None)` previously removed the first
attribute with a matching local name regardless of namespace. It now matches the
attribute by both local name and namespace, with `namespace_uri=None` meaning the
attribute that has *no* namespace. A namespaced `{ns}name` is no longer removed by
a bare `remove_attribute("name")` call. This makes the method consistent with
`get_attribute` / `set_attribute`.

#### Stricter XML name and namespace validation

The DOM and writer construction APIs now reject names that are not well-formed
XML, raising `ValueError`:

- `create_element`, `set_attribute`, `set_qname`, and the `QName` constructor
  validate local names and prefixes against the exact XML 1.0
  `NameStartChar` / `NameChar` productions (disallowed code points such as
  U+00D7, U+00F7, and leading combining marks are now rejected; supplementary
  plane code points `U+10000..U+EFFFF` are accepted).
- The XML Namespaces reserved bindings are enforced: a name cannot use the
  `xmlns` prefix, rebind the `xml` prefix or the XML namespace, or sit in the
  `xmlns` namespace, and a prefix without a namespace URI is rejected.
- `XmlWriter.start_element` / `end_element` / `empty_element` /
  `empty_element_expanded` / `processing_instruction` validate element and
  attribute names and PI targets and can now raise `ValueError`.

### Added

#### Opt-in DTD / entity hardening (defusedxml-style)

`parse`, `parse_bytes`, `Document`, and `Document.from_bytes` accept two new
keyword-only arguments (both default off, so existing behavior is unchanged):

- `forbid_dtd=True` rejects any `<!DOCTYPE` declaration at parse time.
- `forbid_entities=True` rejects `<!ENTITY>` declarations (general and
  parameter) while still allowing the rest of a DTD.

The `etree.XMLParser` facade gains the same `forbid_dtd` / `forbid_entities`
options. Backed by uppsala 0.5.1's `Parser::with_forbid_dtd` /
`with_forbid_entities`.

#### `pyuppsala.etree` — an `lxml.etree`-compatible API

A new pure-Python `pyuppsala.etree` submodule layers an `lxml.etree`-compatible
API over the native `Document` / `Node` tree, for near drop-in use by code
written against `lxml.etree`:

```python
from pyuppsala import etree as ET

root = ET.fromstring("<a x='1'><b>hi</b>tail</a>")
ET.SubElement(root, "c").text = "y"
print(ET.tostring(root, encoding="unicode"))
```

- Elements are live views over a backing native `Document`; object identity is
  stable through a per-document proxy cache (`root[0] is root[0]`). `.text` /
  `.tail` map onto Uppsala's sibling text nodes, so serialization is automatic.
- Factories and node types: `Element`, `SubElement`, `Comment`,
  `ProcessingInstruction` / `PI`, `QName`, `ElementTree`.
- I/O: `fromstring` / `XML`, `fromstringlist`, `parse`, `tostring`, `tounicode`,
  `dump`, `indent`, `iselement`.
- Search: `find` / `findall` / `findtext` / `iterfind` delegate to the stdlib
  `xml.etree.ElementPath` (with element-only `*` / `//*` wildcards);
  `.xpath()`, `XPath`, `ETXPath`, and `XPathEvaluator` delegate to the native
  `XPathEvaluator`.
- Parsing and validation: `XMLParser` (mapping lxml options onto Uppsala's
  security knobs), `register_namespace`, `XMLSchema`.
- lxml-named exception hierarchy (`LxmlError`, `XMLSyntaxError` / `ParseError`,
  `XPathError`, `DocumentInvalid`, `XMLSchemaParseError`, ...) wrapping the
  native pyuppsala exceptions.
- Cross-tree `append` / `insert` / `replace` deep-copy the subtree into the
  target document, carry over namespaces inherited from ancestors, and re-point
  live proxies so existing references stay valid.

`XMLParser` rejects unsupported correctness-affecting options
(`recover`, `dtd_validation`, `resolve_entities=False`, custom targets /
resolvers) and unknown keyword arguments with `NotImplementedError` / `TypeError`
rather than silently ignoring them. See `docs/etree.rst` for the supported
feature matrix.

#### Native helpers backing the etree layer

New methods on the native classes, used by `pyuppsala.etree`:
`Node.{node_id, first_child, last_child, next_sibling, previous_sibling,
namespace_declarations, comment_text, pi_target, pi_data, set_text,
set_pi_data, set_qname}` and `Document.set_namespace_declaration`.

#### Typing stubs

Shipped `python/pyuppsala/__init__.pyi` and `etree.pyi` stubs for IDE and
type-checker support.

### Changed

- The native extension is now built as `pyuppsala._pyuppsala` in a mixed
  Rust + Python package layout; `import pyuppsala` and the existing public API
  are unchanged.
- Native exception types now report their `__module__` as the public
  `pyuppsala` package (rather than `_pyuppsala`), so tracebacks and pickling
  resolve correctly.

## 0.4.0

### Added

- Resource-limit knobs surfaced from the Uppsala 0.4.0 security release:
  `parse` / `parse_bytes` / `Document` / `Document.from_bytes` accept
  keyword-only `max_depth`, `max_entity_expansion`, and `namespace_aware`;
  `XPathEvaluator(*, max_depth=...)`; `XsdRegex(pattern, *, max_depth=...)`;
  `XsdRegex.is_match(input, *, max_steps=...)`.
- Module-level constants `DEFAULT_MAX_DEPTH`, `DEFAULT_MAX_ENTITY_EXPANSION`,
  `DEFAULT_MAX_XPATH_DEPTH`, `DEFAULT_MAX_REGEX_GROUP_DEPTH`, and
  `DEFAULT_MAX_REGEX_STEPS`, mirroring Uppsala's defaults.

### Changed

- Updated the Rust backend to `uppsala` 0.4.0, a security release closing 26
  audit findings (11 High severity). Billion-laughs blocking,
  comment / PI / CDATA round-trip injection sanitization, XSD include
  path-traversal mitigation, and polynomial-ReDoS step caps are enforced
  transparently by Uppsala's defaults.

### Fixed

- Hardened byte decoding in `Document.from_bytes`, and kept UTF-16 detection
  working when resource-limit keyword arguments are supplied.

## 0.3.1

### Added

- Exposed the Uppsala 0.3.0 convenience APIs: `Node.element_text`,
  `Node.get_attribute(name, namespace_uri)`,
  `Node.first_child_element_by_name_ns`, `Node.child_elements_by_name_ns`,
  `Node.matches_name_ns`, `Node.source` / `Node.source_range`,
  `Document.input_text`, and `QName.matches(local_name, namespace_uri)`.
- SIMD-accelerated parsing (SSE2 on x86_64) and XSD fixed-value constraint
  support, inherited automatically from the backend with no API change.

## 0.3.0

Initial public release. Python bindings (via PyO3 / maturin) for the Uppsala
pure-Rust XML library, exposing XML parsing, DOM manipulation, XPath 1.0
evaluation, XSD validation, and XSD regex matching with zero Python-side
dependencies. Core classes: `Document`, `Node`, `QName`, `Attribute`,
`XPathEvaluator`, `XsdValidator`, `ValidationError`, `XmlWriter`, and `XsdRegex`.
