API reference
=============

Resource limits
---------------

The parser, XPath engine, XSD regex engine, and XSLT engine all enforce safe
defaults that block denial-of-service inputs (deep nesting, billion-laughs
entity expansion, deeply-nested XPath/regex/XSLT expressions, broad XPath
traversals, catastrophic regex backtracking). The keyword arguments below let
you raise (or lower) those defaults when you need to.

.. data:: DEFAULT_MAX_DEPTH
   :type: int

   Default maximum element-nesting depth (currently 128).

.. data:: DEFAULT_MAX_ENTITY_EXPANSION
   :type: int

   Default maximum total bytes from entity expansion (currently 1 MiB).

.. data:: DEFAULT_MAX_ENTITY_DEPTH
   :type: int

   Default maximum entity-reference nesting depth (currently 256). Enforced
   internally by the parser to bound recursive entity expansion; there is no
   keyword to override it.

.. data:: DEFAULT_MAX_XPATH_DEPTH
   :type: int

   Default maximum XPath expression-tree depth (currently 32).

.. data:: DEFAULT_MAX_XPATH_NODE_VISITS
   :type: int

   Default maximum number of nodes a single XPath evaluation may visit
   (currently 100,000). Bounds algorithmic-complexity denial-of-service on
   adversarial documents; override per-evaluator with the ``max_node_visits``
   argument to :class:`XPathEvaluator`. The :mod:`pyuppsala.etree` compatibility
   layer also uses this bounded value for ``.xpath()`` by default; raise
   ``pyuppsala.etree.MAX_XPATH_NODE_VISITS`` only for trusted large documents.

.. data:: DEFAULT_MAX_REGEX_GROUP_DEPTH
   :type: int

   Default maximum XSD regex group-nesting depth (currently 64).

.. data:: DEFAULT_MAX_REGEX_STEPS
   :type: int

   Default maximum backtracking steps when matching an XSD regex
   (currently 1,000,000). When the cap is reached the matcher returns
   ``False`` rather than burning CPU.

.. data:: DEFAULT_MAX_XSLT_DEPTH
   :type: int

   Default maximum XSLT template-activation recursion depth. Override with
   ``Xslt(..., max_depth=...)`` only for trusted stylesheets that legitimately
   need deeper recursion.

.. warning::
   Do not source the ``max_depth`` / ``max_entity_expansion`` /
   ``max_node_visits`` / ``max_steps`` / ``max_body`` keyword arguments from
   untrusted input. An attacker who controls a cap can re-enable the DoS class
   it was designed to block.
   These arguments are intended for application authors who have a
   legitimate reason to relax (or tighten) the safe defaults.

Security defaults and boundaries
--------------------------------

.. important::

   Parser APIs keep resource caps enabled by default. ``max_depth=None`` uses
   :data:`DEFAULT_MAX_DEPTH`, ``max_entity_expansion=None`` uses
   :data:`DEFAULT_MAX_ENTITY_EXPANSION`, and ``namespace_aware=None`` leaves
   namespace processing enabled. ``forbid_dtd`` and ``forbid_entities`` default
   to ``False``/``None`` for compatibility; set them to ``True`` when processing
   XML from untrusted sources that should not contain a DOCTYPE or entity
   declarations.

.. important::

   ``Node`` handles are scoped to their owning :class:`Document`. Same-document
   mutators reject foreign nodes with :class:`ValueError`; use
   :meth:`Document.import_subtree` for cross-document copies. XPath context
   nodes must also belong to the :class:`Document` being queried.

.. important::

   Builder and mutation APIs validate XML output safety before data enters the
   native DOM. Element names, attribute names, namespace prefixes, and
   processing-instruction targets must be valid XML names. Namespace bindings
   must obey the reserved ``xml``/``xmlns`` rules. Text, attribute values,
   namespace URIs, comments, CDATA, and processing-instruction data must be XML
   1.0 compatible; illegal C0 controls, NUL, and U+FFFE/U+FFFF raise
   :class:`ValueError` instead of being stored and later sanitized differently
   during serialization.

.. important::

    Network and filesystem fetch helpers (available only when built with the
    default-on ``net`` feature; check :data:`pyuppsala._HAS_NET`) buffer
    response bodies in memory and enforce ``max_body`` for every scheme,
    including ``file://``. The default is 128 MiB. Do not pass
    attacker-controlled URLs without an application allowlist if SSRF or
    local-file reads are in scope; keep ``verify_tls=True`` unless you control
    the endpoint.

.. data:: _HAS_NET
   :type: bool

   ``True`` when the extension was built with the default-on ``net`` feature
   and therefore exports :class:`FetchResult`, :func:`fetch_many`, and
   :func:`fetch_and_parse_many`. Network-free builds set this to ``False`` and
   omit those helpers.

Module-level functions
----------------------

.. function:: parse(xml, *, max_depth=None, max_entity_expansion=None, namespace_aware=None, forbid_dtd=None, forbid_entities=None) -> Document

   Parse an XML string and return a :class:`Document`.

   :param xml: A well-formed XML string.
   :param max_depth: Maximum element-nesting depth.
       Defaults to :data:`DEFAULT_MAX_DEPTH`.
   :param max_entity_expansion: Maximum total bytes produced by entity
       expansion. Defaults to :data:`DEFAULT_MAX_ENTITY_EXPANSION`.
   :param namespace_aware: When ``False``, disables XML namespace processing.
       Defaults to namespace-aware parsing.
   :param forbid_dtd: When ``True``, rejects any ``<!DOCTYPE`` declaration.
       Defaults to ``False``/``None`` for compatibility.
   :param forbid_entities: When ``True``, rejects ``<!ENTITY>`` declarations
       while still allowing other DTD declarations. Defaults to
       ``False``/``None`` for compatibility.
   :raises XmlParseError: If the XML is syntactically malformed or a
       resource cap is exceeded.
   :raises XmlWellFormednessError: If a well-formedness constraint is violated.

   .. important::

      The default parser accepts DTD declarations and entity declarations, but
      entity expansion is capped by :data:`DEFAULT_MAX_ENTITY_EXPANSION` and
      entity-reference nesting is capped internally. Use ``forbid_dtd=True`` or
      ``forbid_entities=True`` for stricter defused-style parsing of untrusted
      XML. Raise ``max_depth`` or ``max_entity_expansion`` only for trusted
      documents that legitimately exceed the defaults.

   .. code-block:: python

      from pyuppsala import parse

      doc = parse("<root>hello</root>")
      print(doc.document_element.text_content)  # "hello"

.. function:: parse_bytes(data, *, max_depth=None, max_entity_expansion=None, namespace_aware=None, forbid_dtd=None, forbid_entities=None) -> Document

   Parse XML from bytes with automatic encoding detection (UTF-8, UTF-16
   LE/BE, with or without a BOM). Encoding detection is applied in all
   cases, so the keyword arguments below never change how the bytes are
   decoded -- UTF-16 input keeps working with or without custom limits.

   :param data: Raw bytes of an XML document.
   :param max_depth: See :func:`parse`.
   :param max_entity_expansion: See :func:`parse`.
   :param namespace_aware: See :func:`parse`.
   :param forbid_dtd: See :func:`parse`.
   :param forbid_entities: See :func:`parse`.
   :raises XmlParseError: If the XML is malformed or a resource cap is exceeded.

   .. important::

      Encoding detection is independent of the parser security knobs. UTF-8 and
      UTF-16 inputs keep working when you tighten ``forbid_dtd`` /
      ``forbid_entities`` or adjust resource caps.

   .. code-block:: python

      from pyuppsala import parse_bytes

      # UTF-8
      doc = parse_bytes(b"<root>hello</root>")

      # UTF-16 LE with BOM
      data = b"\xff\xfe<\x00r\x00o\x00o\x00t\x00/\x00>\x00"
      doc = parse_bytes(data)

.. function:: parse_many(items, *, max_threads=None, max_depth=None, max_entity_expansion=None, namespace_aware=None, forbid_dtd=None, forbid_entities=None) -> list[Document | Exception]

   Parse many XML strings or byte strings in parallel across native threads.

   The result list is index-aligned with ``items``. Each slot is either a
   :class:`Document` or an exception object for that item; one malformed
   document does not fail the whole batch.

   :param items: XML documents as ``str``, ``bytes``, or ``bytearray``.
   :param max_threads: Maximum worker threads. Defaults to native parallelism.
   :param max_depth: See :func:`parse`.
   :param max_entity_expansion: See :func:`parse`.
   :param namespace_aware: See :func:`parse`.
   :param forbid_dtd: See :func:`parse`.
   :param forbid_entities: See :func:`parse`.

   .. important::

      Parser resource limits and ``forbid_*`` settings apply independently to
      every item. Keep the defaults for untrusted batches unless you have a
      trusted reason to raise them. ``max_threads`` controls local CPU
      concurrency; do not expose it as an attacker-controlled value.

.. note::

   The native fetch APIs require the extension to be built with the default-on
   ``net`` feature. Check :data:`pyuppsala._HAS_NET` before using them.

.. class:: FetchResult

   The result of one URL fetch from :func:`fetch_many` or
   :func:`fetch_and_parse_many`.

   .. attribute:: url
      :type: str

      The requested URL.

   .. attribute:: status
      :type: int

      HTTP status code. ``file://`` reads use status ``200``.

   .. attribute:: reason
      :type: str

      Canonical reason phrase, for example ``"OK"``.

   .. attribute:: headers
      :type: dict[str, str]

      Response headers with lowercased keys. Empty for ``file://`` reads.

   .. attribute:: body
      :type: bytes

      Raw response body bytes, transparently gunzipped by the client and capped
      by the caller's ``max_body`` setting.

   .. attribute:: elapsed_ms
      :type: float

      Wall-clock milliseconds spent fetching this item, including retries.

.. function:: fetch_many(urls, *, max_threads=None, timeout=30.0, connect_timeout=10.0, verify_tls=True, follow_redirects=True, retries=0, retry_backoff=0.5, user_agent=None, extra_headers=None, max_body=134_217_728) -> list[FetchResult | Exception]

   Fetch many URLs concurrently in native threads. Each result slot is either a
   :class:`FetchResult` or an exception object; a failed URL does not fail the
   whole batch. Non-2xx HTTP responses are returned as results, not exceptions.

   :param urls: URLs to fetch. ``http://``, ``https://``, and ``file://`` are
       supported by the default ``net`` build.
   :param max_threads: Maximum worker threads. Defaults to native parallelism.
   :param timeout: Per-request total timeout in seconds. Defaults to ``30.0``.
   :param connect_timeout: Connect timeout in seconds. Defaults to ``10.0``.
   :param verify_tls: Verify HTTPS certificates. Defaults to ``True``.
   :param follow_redirects: Follow HTTP redirects. Defaults to ``True``.
   :param retries: Retry count for transient failures. Defaults to ``0``.
   :param retry_backoff: Exponential retry backoff base in seconds. Defaults to
       ``0.5``.
   :param max_body: Maximum response body bytes buffered in memory per item.
       Defaults to ``134_217_728`` (128 MiB) and is enforced for HTTP(S) and
       ``file://`` reads.

   .. important::

      ``fetch_many`` is a fetch primitive, not an SSRF policy engine. If URLs
      can come from untrusted input, apply an application allowlist for schemes,
      hosts, and local-file access before calling it. Keep ``verify_tls=True``
      for HTTPS unless you control the endpoint. Raise ``max_body`` only for
      trusted large responses; oversized HTTP and ``file://`` bodies fail that
      item instead of being read without a cap.

.. function:: fetch_and_parse_many(urls, *, max_threads=None, timeout=30.0, connect_timeout=10.0, verify_tls=True, follow_redirects=True, retries=0, retry_backoff=0.5, user_agent=None, extra_headers=None, max_body=134_217_728, max_depth=None, max_entity_expansion=None, namespace_aware=None, forbid_dtd=None, forbid_entities=None) -> list[tuple[FetchResult, Document] | Exception]

   Fetch many URLs and parse each response as XML on the worker that fetched it.
   Each result slot is a ``(FetchResult, Document)`` tuple or an exception
   object for that item.

   :param max_body: See :func:`fetch_many`.
   :param max_depth: See :func:`parse`.
   :param max_entity_expansion: See :func:`parse`.
   :param namespace_aware: See :func:`parse`.
   :param forbid_dtd: See :func:`parse`.
   :param forbid_entities: See :func:`parse`.

   .. important::

      Both sets of defaults apply: fetches are body-capped at 128 MiB by
      default, and parsing keeps the XML resource limits enabled by default.
      Tighten ``forbid_dtd`` / ``forbid_entities`` for untrusted XML. Do not
      relax TLS verification, body limits, parser limits, or thread counts based
      on attacker-controlled input.

Document
--------

.. class:: Document(xml, *, max_depth=None, max_entity_expansion=None, namespace_aware=None, forbid_dtd=None, forbid_entities=None)

   Parse an XML string into a DOM document.

   :param xml: A well-formed XML string.
   :param max_depth: See :func:`parse`.
   :param max_entity_expansion: See :func:`parse`.
   :param namespace_aware: See :func:`parse`.
   :param forbid_dtd: See :func:`parse`.
   :param forbid_entities: See :func:`parse`.

   .. important::

      ``Document(...)`` uses the same safe parser defaults as :func:`parse`.
      DTDs and entity declarations are accepted for compatibility unless
      ``forbid_dtd=True`` or ``forbid_entities=True`` is set; entity expansion
      is still bounded by the default resource limits.

   .. code-block:: python

      from pyuppsala import Document

      doc = Document("<catalog><book>XML Guide</book></catalog>")
      print(doc.document_element.tag.local_name)  # "catalog"

   .. staticmethod:: from_bytes(data, *, max_depth=None, max_entity_expansion=None, namespace_aware=None, forbid_dtd=None, forbid_entities=None) -> Document

      Parse XML from bytes with automatic encoding detection. See
      :func:`parse_bytes` for the keyword arguments that override the
      safe parser defaults.

      .. code-block:: python

         doc = Document.from_bytes(b"<root/>")

   .. staticmethod:: empty() -> Document

      Create a new empty document with no document element.

      .. code-block:: python

         doc = Document.empty()
         root = doc.create_element("root")
         doc.append_child(doc.root, root)
         print(doc.to_xml())  # "<root/>"

   .. attribute:: root
      :type: Node

      The root node (the Document node itself). This is the parent of the
      document element, processing instructions, and comments at the top level.

   .. attribute:: document_element
      :type: Node | None

      The document element (top-level element), or ``None`` for empty documents.

   .. attribute:: input_text
      :type: str

      The original input text that was parsed to create this document.
      Returns an empty string for programmatically constructed documents.

      Since 0.10.0 the retained input is also the document's backing storage:
      parsed node names, attribute values, and text borrow directly from this
      string instead of holding per-node copies (the *zero-copy* document
      model). Reading it costs one string copy; retaining the document keeps
      the input alive.

      .. code-block:: python

         xml = "<root>hello</root>"
         doc = Document(xml)
         assert doc.input_text == xml

         empty = Document.empty()
         assert empty.input_text == ""

   .. method:: discard_input() -> None

      Compatibility no-op retained for API stability.

      Before 0.10.0 this dropped the retained source text. Under the
      zero-copy document model the decoded input **is** the document's
      backing storage, so it cannot be released while the document is alive.
      Unlike older releases, :attr:`input_text`, :attr:`Node.source`, and
      :attr:`Node.source_range` keep working after this call. To reclaim the
      memory, drop the document (or copy the needed subtree into a fresh
      document first).

   .. attribute:: doctype
      :type: str | None

      The raw ``<!DOCTYPE ...>`` declaration preserved from the source
      (including the ``<!DOCTYPE`` and trailing ``>``), or ``None`` when the
      document has no DOCTYPE or was constructed programmatically. The
      declaration is preserved verbatim for round-trip fidelity but is not
      otherwise processed.

      .. code-block:: python

         doc = Document('<!DOCTYPE root SYSTEM "r.dtd"><root/>')
         assert doc.doctype == '<!DOCTYPE root SYSTEM "r.dtd">'
         assert Document("<root/>").doctype is None

      Use :meth:`to_xml_with_options` with ``include_doctype=True`` to serialize
      it back out.

   .. method:: get_elements_by_tag_name(name: str) -> list[Node]

      Find all elements in the document with the given local tag name.

      .. code-block:: python

         doc = Document("<root><a/><b/><a/></root>")
         elements = doc.get_elements_by_tag_name("a")
         print(len(elements))  # 2

   .. method:: get_elements_by_tag_name_ns(namespace_uri: str, name: str) -> list[Node]

      Find all elements with the given namespace URI and local tag name.

      .. code-block:: python

         doc = Document('<root xmlns:x="urn:ex"><x:item/><x:item/></root>')
         items = doc.get_elements_by_tag_name_ns("urn:ex", "item")
         print(len(items))  # 2

   **Tree mutation**

   .. important::

      ``Node`` ids are document-scoped. The same-document mutators below reject
      any ``Node`` argument from another :class:`Document` with
      :class:`ValueError`; they do not reinterpret foreign node ids in the
      receiver document. Use :meth:`import_subtree` to copy a subtree from a
      different document.

   .. method:: create_element(local_name, namespace_uri=None, prefix=None) -> Node

      Create a new element node. The node is not yet attached to the tree;
      use :meth:`append_child`, :meth:`insert_before`, or :meth:`insert_after`
      to place it.

      ``local_name`` and ``prefix`` must be XML NCNames. A prefix requires a
      namespace URI, and the reserved XML namespace bindings are enforced. The
      ``namespace_uri`` string must be XML-compatible text.

      .. code-block:: python

         doc = Document.empty()
         root = doc.create_element("root")
         doc.append_child(doc.root, root)

         # With namespace prefix
         child = doc.create_element("item", namespace_uri="urn:ex", prefix="x")
         doc.append_child(root, child)
         print(doc.to_xml())  # '<root><x:item/></root>'

   .. method:: create_text(text: str) -> Node

      Create a new text node. ``text`` must be XML-compatible text.

      .. code-block:: python

         doc = Document("<root/>")
         root = doc.document_element
         text = doc.create_text("hello world")
         doc.append_child(root, text)
         print(doc.to_xml())  # "<root>hello world</root>"

   .. method:: create_comment(text: str) -> Node

      Create a new comment node. ``text`` must be XML-compatible text.

      .. code-block:: python

         doc = Document("<root/>")
         comment = doc.create_comment(" generated by pyuppsala ")
         doc.append_child(doc.document_element, comment)
         print(doc.to_xml())  # "<root><!-- generated by pyuppsala --></root>"

   .. method:: create_cdata(text: str) -> Node

      Create a new CDATA section node. ``text`` must be XML-compatible text.

      .. code-block:: python

         doc = Document("<root/>")
         cdata = doc.create_cdata("function() { return 1 < 2; }")
         doc.append_child(doc.document_element, cdata)
         print(doc.to_xml())
         # <root><![CDATA[function() { return 1 < 2; }]]></root>

   .. method:: create_processing_instruction(target: str, data: str | None = None) -> Node

      Create a new processing instruction node. ``target`` must be a valid XML
      name and cannot be the reserved ``xml`` target; ``data`` must be
      XML-compatible text when provided.

      .. code-block:: python

         doc = Document("<root/>")
         pi = doc.create_processing_instruction("xml-stylesheet", 'type="text/xsl" href="style.xsl"')
         doc.insert_before(doc.root, pi, doc.document_element)
         print(doc.to_xml())
         # <?xml-stylesheet type="text/xsl" href="style.xsl"?><root/>

   .. method:: append_child(parent: Node, child: Node) -> None

      Append *child* as the last child of *parent*.
      Both nodes must belong to this document.

      .. code-block:: python

         doc = Document("<root><a/></root>")
         root = doc.document_element
         b = doc.create_element("b")
         doc.append_child(root, b)
         print(doc.to_xml())  # "<root><a/><b/></root>"

   .. method:: import_subtree(source: Node, inherit_ns: bool = False) -> Node

      Deep-copy *source* from a different :class:`Document` into this document
      and return the new, detached node. Use this when you intentionally need a
      cross-document copy; same-document mutators reject foreign node handles.

      The element's own ``xmlns`` declarations are always copied. With the
      default ``inherit_ns=False``, bindings the subtree inherits from ancestors
      *outside* it (a prefix or default namespace declared further up the
      source tree) are not redeclared, so re-binding them in the destination is
      the caller's responsibility. With ``inherit_ns=True`` every in-scope
      binding the source inherits but does not declare itself is redeclared on
      the clone, nearest ancestor winning, so the copy serializes standalone
      exactly as the original did in context. The etree layer's cross-document
      ``append``/``extend`` and ``copy.deepcopy`` use this mode.

      :raises ValueError: If *source* already belongs to this document, is a
          document root, or is an attribute node.

      .. code-block:: python

         src = Document("<items><item/></items>")
         dst = Document("<root/>")
         clone = dst.import_subtree(src.document_element.children[0])
         dst.append_child(dst.document_element, clone)
         print(dst.to_xml())  # "<root><item/></root>"

         src = Document('<p:items xmlns:p="urn:p"><p:item/></p:items>')
         item = src.document_element.children[0]
         dst = Document("<root/>")
         dst.append_child(dst.document_element, dst.import_subtree(item, inherit_ns=True))
         print(dst.to_xml())  # '<root><p:item xmlns:p="urn:p"/></root>'

   .. method:: insert_before(parent: Node, new_child: Node, reference: Node) -> None

      Insert *new_child* before *reference* under *parent*.
      All node arguments must belong to this document.

      .. code-block:: python

         doc = Document("<root><b/></root>")
         root = doc.document_element
         a = doc.create_element("a")
         doc.insert_before(root, a, root.children[0])
         print(doc.to_xml())  # "<root><a/><b/></root>"

   .. method:: insert_after(parent: Node, new_child: Node, reference: Node) -> None

      Insert *new_child* after *reference* under *parent*.
      All node arguments must belong to this document.

      .. code-block:: python

         doc = Document("<root><a/></root>")
         root = doc.document_element
         b = doc.create_element("b")
         doc.insert_after(root, b, root.children[0])
         print(doc.to_xml())  # "<root><a/><b/></root>"

   .. method:: remove_child(parent: Node, child: Node) -> None

      Remove *child* from *parent*.
      Both nodes must belong to this document.

      .. code-block:: python

         doc = Document("<root><a/><b/></root>")
         root = doc.document_element
         a = root.children[0]
         doc.remove_child(root, a)
         print(doc.to_xml())  # "<root><b/></root>"

   .. method:: replace_child(parent: Node, new_child: Node, old_child: Node) -> None

      Replace *old_child* with *new_child* under *parent*.
      All node arguments must belong to this document.

      .. code-block:: python

         doc = Document("<root><old/></root>")
         root = doc.document_element
         new = doc.create_element("new")
         doc.replace_child(root, new, root.children[0])
         print(doc.to_xml())  # "<root><new/></root>"

   .. method:: detach(node: Node) -> None

      Detach *node* from its parent. The node remains valid and can be
      re-attached elsewhere. The node must belong to this document.

      .. code-block:: python

         doc = Document("<root><a/><b/><c/></root>")
         root = doc.document_element
         b = root.children[1]
         doc.detach(b)
         print(len(root.children))  # 2

         # Re-attach at the end
         doc.append_child(root, b)
         print(doc.to_xml())  # "<root><a/><c/><b/></root>"

   .. method:: set_namespace_declaration(node: Node, prefix: str | None, uri: str) -> None

      Add or replace an ``xmlns`` declaration on an element node. ``prefix=None``
      sets the default namespace. ``uri`` must be XML-compatible text. The node
      must belong to this document.

      :raises ValueError: If *node* is foreign, is not an element, or attempts
          to bind reserved XML namespace prefixes incorrectly. The ``xmlns``
          prefix cannot be declared, the ``xmlns`` namespace cannot be
          declared, and the ``xml`` prefix / XML namespace must use their
          standard binding.

      .. code-block:: python

         doc = Document("<root/>")
         doc.set_namespace_declaration(doc.document_element, "p", "urn:test")
         print(doc.to_xml())  # '<root xmlns:p="urn:test"/>'

   .. method:: postprocess_parse_options(remove_comments: bool, remove_pis: bool, strip_cdata: bool) -> None

      Apply the same native post-parse transforms used by
      :class:`pyuppsala.etree.XMLParser`: remove comments, remove processing
      instructions, and optionally convert CDATA nodes to text while coalescing
      adjacent text runs.

      This is mainly a bridge for the etree layer. Application code usually
      passes these options through :class:`pyuppsala.etree.XMLParser` instead.

   **Serialization**

   .. method:: to_xml() -> str

      Serialize the document to a compact XML string.

      .. code-block:: python

         doc = Document("<root>  <child/>  </root>")
         print(doc.to_xml())  # "<root>  <child/>  </root>"

   .. method:: to_xml_with_options(indent=None, expand_empty_elements=False, include_doctype=False) -> str

      Serialize with formatting options.

      :param indent: Indentation string (e.g. ``"  "``), or ``None`` for compact output.
      :param expand_empty_elements: If ``True``, write ``<foo></foo>`` instead of ``<foo/>``.
      :param include_doctype: If ``True`` and the document preserved a
          ``<!DOCTYPE ...>`` declaration (see :attr:`doctype`), serialize it
          ahead of the root element. Defaults to ``False`` so a parsed DTD is
          not re-emitted unless the caller deliberately opts in.

      .. code-block:: python

         doc = Document('<!DOCTYPE root><root/>')
         assert doc.to_xml() == "<root/>"  # DOCTYPE dropped by default
         assert doc.to_xml_with_options(include_doctype=True) == "<!DOCTYPE root><root/>"

         doc = Document("<root><a/><b>text</b></root>")

         # Pretty-print with 2-space indent
         print(doc.to_xml_with_options(indent="  "))
         # <root>
         #   <a/>
         #   <b>text</b>
         # </root>

         # Expand empty elements (useful for HTML compatibility)
         print(doc.to_xml_with_options(expand_empty_elements=True))
         # "<root><a></a><b>text</b></root>"

   .. method:: to_xml_bytes_with_options(indent=None, expand_empty_elements=False, include_doctype=False) -> bytes

      Same output and parameters as :meth:`to_xml_with_options`, returned as
      UTF-8 ``bytes`` with a single copy out of the native serializer. Prefer it
      when the result is handed to another native consumer (for example
      pybergshamra's document APIs) or written out as bytes, so a multi-megabyte
      document is not decoded into a Python ``str`` only to be re-encoded.

      .. code-block:: python

         doc = Document("<root><a/></root>")
         assert doc.to_xml_bytes_with_options() == doc.to_xml().encode("utf-8")

   .. method:: write_to_file(path: str) -> None

      Write the serialized document to a file.

      .. code-block:: python

         doc = Document("<config><setting>value</setting></config>")
         doc.write_to_file("/tmp/config.xml")

   **XPath**

   .. method:: prepare_xpath() -> None

      Build internal indices required for XPath evaluation. Call this once
      before using :class:`XPathEvaluator` on this document. If you modify
      the DOM after calling this, call it again.

      .. code-block:: python

         doc = Document('<root attr="val"><child/></root>')
         doc.prepare_xpath()
         # Now XPath queries can access attribute nodes

Node
----

.. class:: Node

   A lightweight handle to a node in a :class:`Document`. Nodes do not own
   their data -- the ``Document`` does. Do not use a ``Node`` after its parent
   ``Document`` has been garbage-collected.

   .. attribute:: kind
      :type: str

      The kind of this node. One of: ``"document"``, ``"element"``, ``"text"``,
      ``"comment"``, ``"processing_instruction"``, ``"cdata"``, ``"attribute"``.

      .. code-block:: python

         doc = Document("<root>text<!-- comment --></root>")
         root = doc.document_element
         print(root.kind)              # "element"
         print(root.children[0].kind)  # "text"
         print(root.children[1].kind)  # "comment"

   .. attribute:: tag
      :type: QName | None

      The tag name for element nodes, or ``None`` for other kinds.

      .. code-block:: python

         doc = Document('<ns:root xmlns:ns="urn:ex"/>')
         root = doc.document_element
         print(root.tag.local_name)     # "root"
         print(root.tag.namespace_uri)  # "urn:ex"
         print(root.tag.prefix)         # "ns"
         print(root.tag.prefixed_name)  # "ns:root"

   .. method:: clark_tag() -> str | None

      Return the element tag in Clark notation (``"{uri}local"``), or a bare
      local name for no-namespace elements. Returns ``None`` for non-element
      nodes. This is the native fast path used by the etree ``.tag`` property
      to avoid constructing a :class:`QName` object for every tag access.

   .. attribute:: text
      :type: str | None

      The text content for text, comment, and CDATA nodes, or ``None``.

      .. code-block:: python

         doc = Document("<root>hello</root>")
         text_node = doc.document_element.children[0]
         print(text_node.text)  # "hello"
         print(doc.document_element.text)  # None (element, not text)

   .. attribute:: attribute_value
      :type: str | None

      For attribute nodes returned by XPath attribute-axis selections, the
      attribute's string value. Returns ``None`` for all other node kinds. The
      etree layer uses this to return ``xpath("//@id")`` results as plain
      strings.

   .. attribute:: text_content
      :type: str

      Recursively collected text content of this node and all descendants.

      .. code-block:: python

         doc = Document("<p>Hello <b>world</b>!</p>")
         print(doc.document_element.text_content)  # "Hello world!"

   .. attribute:: element_text
      :type: str | None

      The text of the first Text or CDATA child, or ``None``. This is a fast
      way to get the text content of simple elements like ``<name>value</name>``
      without recursing into descendants.

      .. code-block:: python

         doc = Document("<root><name>Alice</name><bio>A <b>bold</b> person</bio></root>")
         root = doc.document_element
         name = root.children[0]
         bio = root.children[1]

         print(name.element_text)  # "Alice"
         print(bio.element_text)   # "A " (only first text child, not recursive)
         print(bio.text_content)   # "A bold person" (recursive)

   .. attribute:: attributes
      :type: list[Attribute]

      The list of attributes for element nodes (empty list for non-elements).

      .. code-block:: python

         doc = Document('<item id="1" status="active"/>')
         for attr in doc.document_element.attributes:
             print(f"{attr.name}: {attr.value}")
         # id: 1
         # status: active

   .. attribute:: parent
      :type: Node | None

      The parent node, or ``None`` for the document root.

      .. code-block:: python

         doc = Document("<root><child/></root>")
         child = doc.document_element.children[0]
         print(child.parent.tag.local_name)  # "root"

   .. attribute:: children
      :type: list[Node]

      The child nodes.

      .. code-block:: python

         doc = Document("<root><a/><b/><c/></root>")
         for child in doc.document_element.children:
             print(child.tag.local_name)  # a, b, c

   .. method:: content_children() -> list[Node]

      Return only children that etree treats as element content: elements,
      comments, and processing instructions. Text and CDATA children are
      excluded because etree exposes them through ``.text`` and ``.tail``.

   .. method:: content_child_count() -> int

      Count content children without materialising them. This backs
      ``len(etree_element)`` and avoids allocating a temporary child list on
      hot whole-tree traversal paths.

   .. attribute:: node_id
      :type: int

      Stable integer identity for this node within its owning
      :class:`Document`. Node ids are document-scoped; do not compare ids from
      different documents.

   .. method:: iter_descendants(tag: str | None = None) -> Iterator[Node]

      Native lazy pre-order walk over this node and its subtree. ``tag`` follows
      etree/lxml ``Element.iter(tag)`` semantics: ``None`` yields elements,
      comments, and processing instructions; ``"*"`` yields elements only; a
      bare local name or Clark name yields matching elements. The starting node
      is included when it matches.

   .. attribute:: first_child
      :type: Node | None

      The first child node, or ``None``.

   .. attribute:: last_child
      :type: Node | None

      The last child node, or ``None``.

   .. attribute:: next_sibling
      :type: Node | None

      The next sibling node, or ``None``.

   .. attribute:: previous_sibling
      :type: Node | None

      The previous sibling node, or ``None``.

   .. attribute:: namespace_declarations
      :type: list[tuple[str | None, str]]

      Namespace declarations attached directly to this element. The prefix is
      ``None`` for the default namespace. Declarations inherited from ancestors
      are not included.

   .. method:: nsmap() -> list[tuple[str | None, str]]

      Return in-scope namespace declarations for this element, ordered
      outermost ancestor first so that ``dict(node.nsmap())`` has inner
      declarations overriding outer ones. This is the native backing for
      ``pyuppsala.etree``'s ``_Element.nsmap`` property.

   .. method:: leading_text_run() -> str | None

      Return the contiguous Text/CDATA run at the beginning of this element's
      children, concatenated as one string. This is the native backing for
      etree ``.text`` and is faster than stepping through each child from
      Python.

   .. method:: tail_text_run() -> str | None

      Return the contiguous Text/CDATA run immediately following this node,
      concatenated as one string. This is the native backing for etree
      ``.tail``.

   .. attribute:: comment_text
      :type: str | None

      The content of a comment node, or ``None`` for other node kinds.

   .. attribute:: pi_target
      :type: str | None

      The target of a processing-instruction node, or ``None``.

   .. attribute:: pi_data
      :type: str | None

      The data of a processing-instruction node, or ``None``.

   .. attribute:: line
      :type: int

      The line number of this node in the original source (1-based).

   .. attribute:: column
      :type: int

      The column number of this node in the original source.

      .. code-block:: python

         xml = "<root>\n  <child/>\n</root>"
         doc = Document(xml)
         child = doc.document_element.children[0]
         print(f"line {child.line}, column {child.column}")  # line 2, column 3

   .. attribute:: source_range
      :type: tuple[int, int] | None

      The byte range ``(start, end)`` of this node in the original source.
      Returns ``None`` for programmatically created nodes.

      .. code-block:: python

         xml = "<root><child>text</child></root>"
         doc = Document(xml)
         child = doc.document_element.children[0]
         start, end = child.source_range
         print(xml[start:end])  # "<child>text</child>"

   .. attribute:: source
      :type: str | None

      The original source text of this node. Returns ``None`` for
      programmatically created nodes.

      .. code-block:: python

         xml = '<root><item id="1">hello</item></root>'
         doc = Document(xml)
         item = doc.document_element.children[0]
         print(item.source)  # '<item id="1">hello</item>'

         # Programmatically created nodes have no source
         new_elem = doc.create_element("new")
         print(new_elem.source)  # None

   .. method:: set_text(content: str) -> None

      Replace the content of a Text, CDATA, or Comment node in place. Raises
      :class:`ValueError` for other node kinds. ``content`` must be
      XML-compatible text.

   .. method:: set_pi_data(data: str | None = None) -> None

      Replace the data of a processing-instruction node. Raises
      :class:`ValueError` for other node kinds. ``data`` must be XML-compatible
      text when provided.

   .. method:: set_qname(local_name: str, namespace_uri: str | None = None, prefix: str | None = None) -> None

      Rename an element node in place. ``local_name`` and ``prefix`` must be
      XML NCNames, a prefix requires a namespace URI, ``namespace_uri`` must be
      XML-compatible text, and the reserved ``xml``/``xmlns`` namespace bindings
      are enforced.

   .. method:: get_attribute(name: str, namespace_uri: str | None = None) -> str | None

      Get an attribute value by local name, optionally filtered by namespace.
      With ``namespace_uri=None`` this preserves the historical pyuppsala
      low-level behavior of looking up by local name.

      .. code-block:: python

         doc = Document('<item id="42" xml:lang="en"/>')
         item = doc.document_element
         print(item.get_attribute("id"))  # "42"

         # With namespace
         print(item.get_attribute("lang", namespace_uri="http://www.w3.org/XML/1998/namespace"))  # "en"

         # Missing attribute
         print(item.get_attribute("missing"))  # None

   .. method:: get_attribute_exact(name: str, namespace_uri: str | None = None) -> str | None

      Get an attribute by exact namespace URI and local name. Unlike
      :meth:`get_attribute`, ``namespace_uri=None`` means the no-namespace
      attribute only. This is the behavior used by the etree layer for
      lxml-compatible plain ``elem.get("name")`` reads.

      .. code-block:: python

         doc = Document('<item xmlns:x="urn:x" x:k="namespaced" k="plain"/>')
         item = doc.document_element

         print(item.get_attribute_exact("k"))          # "plain"
         print(item.get_attribute_exact("k", "urn:x")) # "namespaced"

   .. method:: set_attribute(name, value, namespace_uri=None, prefix=None) -> str | None

      Set an attribute. Returns the previous value, or ``None``. ``name`` and
      ``prefix`` must be XML NCNames, a prefix requires a namespace URI,
      ``namespace_uri`` and ``value`` must be XML-compatible text, and the
      reserved ``xml``/``xmlns`` namespace bindings are enforced.

      .. code-block:: python

         doc = Document('<item id="1"/>')
         item = doc.document_element

         # Set a new attribute
         old = item.set_attribute("status", "active")
         print(old)  # None

         # Update an existing attribute
         old = item.set_attribute("id", "2")
         print(old)  # "1"

         print(doc.to_xml())  # '<item id="2" status="active"/>'

   .. method:: remove_attribute(name: str, namespace_uri: str | None = None) -> str | None

      Remove an attribute and return its old value, or ``None`` if absent.

      The attribute is matched by both local name and namespace. With
      ``namespace_uri=None`` (the default) only the attribute that has *no*
      namespace is removed; passing a URI removes the attribute in exactly that
      namespace. In both cases an attribute that merely shares the local name in
      a different namespace is left untouched (mirroring ``get_attribute`` and
      ``set_attribute``).

      .. code-block:: python

         doc = Document('<item id="1" status="draft"/>')
         item = doc.document_element
         old = item.remove_attribute("status")
         print(old)  # "draft"
         print(doc.to_xml())  # '<item id="1"/>'

         # Namespaced attributes require the matching URI; a plain name does
         # not remove a namespaced attribute that shares the local name.
         doc = Document('<item xmlns:x="urn:x" x:status="ok"/>')
         item = doc.document_element
         print(item.remove_attribute("status"))            # None (no-namespace)
         print(item.remove_attribute("status", "urn:x"))   # "ok"

   .. method:: to_xml() -> str

      Serialize this node and its subtree to XML.

      .. code-block:: python

         doc = Document("<root><child>hello</child></root>")
         child = doc.document_element.children[0]
         print(child.to_xml())  # "<child>hello</child>"

   .. method:: to_xml_with_options(indent=None, expand_empty_elements=False) -> str

      Serialize this subtree with formatting options.

      .. code-block:: python

         doc = Document("<root><a><b/></a></root>")
         a = doc.document_element.children[0]
         print(a.to_xml_with_options(indent="  "))
         # <a>
         #   <b/>
         # </a>

   .. method:: get_elements_by_tag_name(name: str) -> list[Node]

      Find descendant elements by local tag name.

      .. code-block:: python

         doc = Document("<root><a><b/></a><b/></root>")
         root = doc.document_element
         bs = root.get_elements_by_tag_name("b")
         print(len(bs))  # 2 (finds nested elements too)

   .. method:: get_elements_by_tag_name_ns(namespace_uri: str, name: str) -> list[Node]

      Find descendant elements by namespace URI and local tag name.

      .. code-block:: python

         doc = Document('<root xmlns:x="urn:ex"><x:item/><item/><x:item/></root>')
         root = doc.document_element
         items = root.get_elements_by_tag_name_ns("urn:ex", "item")
         print(len(items))  # 2 (only the namespaced ones)

   .. method:: first_child_element_by_name_ns(namespace_uri: str, local_name: str) -> Node | None

      Find the first direct child element matching the given namespace URI
      and local name. Only searches direct children, not descendants.

      .. code-block:: python

         doc = Document("""\
         <root xmlns:a="urn:example">
           <a:name>Alice</a:name>
           <a:age>30</a:age>
           <a:name>Bob</a:name>
         </root>
         """)
         root = doc.document_element

         first_name = root.first_child_element_by_name_ns("urn:example", "name")
         print(first_name.element_text)  # "Alice"

         # Returns None if not found
         missing = root.first_child_element_by_name_ns("urn:example", "email")
         print(missing)  # None

   .. method:: child_elements_by_name_ns(namespace_uri: str, local_name: str) -> list[Node]

      Find all direct child elements matching the given namespace URI and
      local name. Only searches direct children, not descendants.

      .. code-block:: python

         doc = Document("""\
         <root xmlns:a="urn:example">
           <a:item>first</a:item>
           <a:other>skip</a:other>
           <a:item>second</a:item>
         </root>
         """)
         root = doc.document_element

         items = root.child_elements_by_name_ns("urn:example", "item")
         for item in items:
             print(item.element_text)
         # first
         # second

   .. method:: matches_name_ns(namespace_uri: str, local_name: str) -> bool

      Check whether this element matches the given namespace URI and local
      name. Returns ``False`` for non-element nodes.

      .. code-block:: python

         doc = Document('<a:root xmlns:a="urn:example">text</a:root>')
         root = doc.document_element

         print(root.matches_name_ns("urn:example", "root"))  # True
         print(root.matches_name_ns("urn:other", "root"))    # False

         # Text nodes always return False
         text_node = root.children[0]
         print(text_node.matches_name_ns("urn:example", "root"))  # False

   **Protocols**

   - ``len(node)`` returns the number of child nodes.
   - ``for child in node`` iterates over children.
   - ``node[i]`` returns the *i*-th child (supports negative indices).
   - ``bool(node)`` is always ``True``.
   - ``str(node)`` returns :meth:`to_xml`.
   - ``repr(node)`` returns a short description like ``Node(<root>)``.

   .. code-block:: python

      doc = Document("<root><a/><b/><c/></root>")
      root = doc.document_element

      print(len(root))    # 3
      print(root[0].tag.local_name)   # "a"
      print(root[-1].tag.local_name)  # "c"

      for child in root:
          print(child.tag.local_name, end=" ")  # a b c

QName
-----

.. class:: QName(local_name, namespace_uri=None, prefix=None)

   A qualified XML name.

   ``local_name`` and ``prefix`` must be XML NCNames. If ``prefix`` is given,
   ``namespace_uri`` must also be given, and ``namespace_uri`` must be
   XML-compatible text. The reserved XML namespace bindings are enforced:
   ``xmlns`` cannot be used as a name prefix, the ``xmlns`` namespace cannot be
   used for normal element or attribute names, and the ``xml`` prefix can only
   refer to ``http://www.w3.org/XML/1998/namespace``.

   .. code-block:: python

      from pyuppsala import QName

      # Local name only
      q = QName("root")
      print(q.local_name)  # "root"

      # With namespace
      q = QName("item", namespace_uri="urn:example", prefix="ex")
      print(q.prefixed_name)   # "ex:item"
      print(q.namespace_uri)   # "urn:example"

   .. attribute:: local_name
      :type: str

   .. attribute:: namespace_uri
      :type: str | None

   .. attribute:: prefix
      :type: str | None

   .. attribute:: prefixed_name
      :type: str

      The prefixed form (e.g. ``"ns:item"``) or just the local name.

   .. method:: matches(local_name: str, namespace_uri: str | None = None) -> bool

      Check whether this QName matches the given local name and optional
      namespace URI. Prefix is ignored.

      .. code-block:: python

         from pyuppsala import QName

         q = QName("item", namespace_uri="urn:example", prefix="ex")

         print(q.matches("item", namespace_uri="urn:example"))  # True
         print(q.matches("item", namespace_uri="urn:other"))    # False
         print(q.matches("item"))                                # False (namespace mismatch)
         print(q.matches("other", namespace_uri="urn:example")) # False

         # QName without namespace
         q2 = QName("root")
         print(q2.matches("root"))                               # True
         print(q2.matches("root", namespace_uri="urn:example"))  # False

   Equality is by ``local_name`` and ``namespace_uri`` (prefix is ignored).
   QNames are hashable.

   .. code-block:: python

      from pyuppsala import QName

      # Same namespace, different prefix -- equal
      a = QName("item", namespace_uri="urn:ex", prefix="a")
      b = QName("item", namespace_uri="urn:ex", prefix="b")
      print(a == b)  # True

      # Can be used in sets and as dict keys
      names = {a, b}
      print(len(names))  # 1

Attribute
---------

.. class:: Attribute

   An XML attribute.

   .. attribute:: name
      :type: QName

   .. attribute:: value
      :type: str

   .. code-block:: python

      doc = Document('<item id="1" status="active"/>')
      attrs = doc.document_element.attributes
      for attr in attrs:
          print(f"{attr.name.local_name}={attr.value}")
      # id=1
      # status=active

XPathEvaluator
--------------

.. class:: XPathEvaluator(*, max_depth=None, max_node_visits=None)

   XPath 1.0 expression evaluator.

   :param max_depth: Maximum XPath expression-tree depth.
       Defaults to :data:`DEFAULT_MAX_XPATH_DEPTH`.
   :param max_node_visits: Maximum number of nodes a single evaluation may
       visit before raising :class:`XPathError`. Defaults to
       :data:`DEFAULT_MAX_XPATH_NODE_VISITS`. Lower it to tighten the
       anti-denial-of-service budget on adversarial documents.

   .. important::

      With no keyword arguments, the evaluator uses the native safe defaults:
      :data:`DEFAULT_MAX_XPATH_DEPTH` for expression depth and
      :data:`DEFAULT_MAX_XPATH_NODE_VISITS` for traversal breadth. Raise these
      limits only for trusted documents and expressions. When passing
      ``context=...`` to :meth:`evaluate` or :meth:`select`, the context
      :class:`Node` must belong to the queried :class:`Document`; foreign
      context nodes raise :class:`ValueError`.

   .. code-block:: python

      from pyuppsala import Document, XPathEvaluator

      doc = Document("<root><a>1</a><b>2</b><a>3</a></root>")
      doc.prepare_xpath()
      xpath = XPathEvaluator()

   .. method:: add_namespace(prefix: str, uri: str) -> None

      Register a namespace prefix for use in XPath expressions.

      .. code-block:: python

         xpath = XPathEvaluator()
         xpath.add_namespace("soap", "http://schemas.xmlsoap.org/soap/envelope/")
         xpath.add_namespace("m", "urn:example")

   .. method:: evaluate(doc, expr, context=None) -> list[Node] | bool | float | str

      Evaluate an XPath expression. The return type depends on the XPath
      result type:

      - **Node-set** -> ``list[Node]``
      - **Boolean** -> ``bool``
      - **Number** -> ``float``
      - **String** -> ``str``

      :param doc: The :class:`Document` to query (must have :meth:`~Document.prepare_xpath` called).
      :param expr: An XPath 1.0 expression string.
      :param context: Optional context node. Defaults to the document root.
          Must belong to *doc*.
      :raises XPathError: If the expression is invalid.
      :raises ValueError: If *context* belongs to a different document.

      .. code-block:: python

         doc = Document("<root><item>A</item><item>B</item></root>")
         doc.prepare_xpath()
         xpath = XPathEvaluator()

         # Node-set
         nodes = xpath.evaluate(doc, "//item")
         print(len(nodes))  # 2

         # String
         text = xpath.evaluate(doc, "string(//item[1])")
         print(text)  # "A"

         # Number
         count = xpath.evaluate(doc, "count(//item)")
         print(count)  # 2.0

         # Boolean
         has_items = xpath.evaluate(doc, "boolean(//item)")
         print(has_items)  # True

         # With context node
         root = doc.document_element
         first_child = xpath.evaluate(doc, "string(item[1])", context=root)
         print(first_child)  # "A"

   .. method:: select(doc, expr, context=None) -> list[Node]

      Evaluate an XPath expression and return matching nodes. This is a
      convenience method equivalent to ``evaluate()`` when the result is a
      node-set.

      :param context: Optional context node. Defaults to the document root.
          Must belong to *doc*.
      :raises ValueError: If *context* belongs to a different document.

      .. code-block:: python

         doc = Document('<root><a id="1"/><b/><a id="2"/></root>')
         doc.prepare_xpath()
         xpath = XPathEvaluator()

         nodes = xpath.select(doc, "//a")
         for node in nodes:
             print(node.get_attribute("id"))  # "1", "2"

XsdValidator
------------

.. class:: XsdValidator(schema_xml: str, *, lenient: bool = False, enforce_qname_length_facets: bool = True)

   XSD schema validator. Supports XSD structures and datatypes, 44+ built-in
   types, facets, complex types, extensions, restrictions, list types,
   wildcards, substitution groups, identity constraints, and fixed-value
   constraints.

   :param schema_xml: An XSD schema as an XML string.
   :param lenient: Enable libxml2-compatible datatype validation for schema
       defaults/fixed values and instance validation (default ``False``).
   :param enforce_qname_length_facets: Enforce length facets on ``xs:QName``
       and ``xs:NOTATION`` values during schema construction and validation
       (default ``True``).

   .. code-block:: python

      from pyuppsala import XsdValidator

      schema = """\
      <xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema">
        <xs:element name="age" type="xs:positiveInteger"/>
      </xs:schema>
      """
      validator = XsdValidator(schema)

   .. staticmethod:: from_file(schema_xml: str, base_path: str, *, lenient: bool = False, enforce_qname_length_facets: bool = True) -> XsdValidator

      Create a validator that resolves ``xs:include``, ``xs:import``, and
      ``xs:redefine`` relative to *base_path*.

      .. important::

         ``base_path`` is used for local schema resolution. Treat schemas and
         their include/import paths as trusted configuration, not as
         attacker-controlled input.

      .. code-block:: python

         import os
         schema_dir = "/path/to/schemas"
         with open(os.path.join(schema_dir, "main.xsd")) as f:
             schema_xml = f.read()
         validator = XsdValidator.from_file(schema_xml, schema_dir)

   .. method:: validate(doc: Document) -> list[ValidationError]

      Validate a parsed document. Returns a list of errors (empty = valid).

      .. code-block:: python

         from pyuppsala import Document, XsdValidator

         schema = """\
         <xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema">
           <xs:element name="name" type="xs:string"/>
         </xs:schema>
         """
         validator = XsdValidator(schema)

         doc = Document("<name>Alice</name>")
         errors = validator.validate(doc)
         print(len(errors))  # 0

   .. method:: validate_node(node: Node) -> list[ValidationError]

      Validate one element and its subtree in place, without serializing and
      reparsing. A document root needing no namespace adjustment is read
      directly; any other element is copied into a temporary native document
      so identity constraints cannot see its siblings, with inherited
      namespace bindings and effective default namespaces preserved. The
      source is never mutated and the GIL is released. This is the path behind
      :meth:`pyuppsala.etree.XMLSchema.validate`;
      ``experimental_validate_node`` remains as an alias.

      :raises RuntimeError: If *node* is not an element.

      .. code-block:: python

         doc = Document("<people><name>Alice</name><name/></people>")
         names = doc.document_element.children
         assert validator.validate_node(names[0]) == []
         assert validator.validate_node(names[1]) == []  # xs:string allows empty

   .. method:: validate_str(xml: str) -> list[ValidationError]

      Parse and validate an XML string in one step.

      .. code-block:: python

         errors = validator.validate_str("<name>Alice</name>")
         print(len(errors))  # 0

   .. method:: is_valid(doc: Document) -> bool

      Quick boolean check.

      .. code-block:: python

         doc = Document("<name>Alice</name>")
         print(validator.is_valid(doc))  # True

   .. method:: is_valid_str(xml: str) -> bool

      Quick boolean check from a string. Returns ``False`` for malformed XML
      instead of raising.

      .. code-block:: python

         print(validator.is_valid_str("<name>Alice</name>"))  # True
         print(validator.is_valid_str("<name><bad/></name>"))  # False
         print(validator.is_valid_str("<unclosed"))  # False (malformed)

   .. method:: set_lenient(lenient: bool) -> None

      Enable **lenient**, libxml2-compatible validation of built-in datatypes.
      Off by default (strict).

      Strict mode applies a few built-in datatype checks that are tighter than
      libxml2/lxml. The most common one to hit in practice: an ``anyURI`` value
      that contains a **space** is rejected in strict mode but accepted by
      libxml2 (and therefore by ``lxml``). Real-world documents rely on this
      leniency -- for example SAML metadata whose ``anyURI`` fields hold a value
      with an embedded space. Enable lenient mode when you want validation
      results that match ``lxml.etree.XMLSchema``:

      .. code-block:: python

         validator = XsdValidator.from_file(schema_xml, schema_dir)
         validator.set_lenient(True)   # match libxml2/lxml leniency
         errors = validator.validate_str(metadata_xml)

      Lenient mode only relaxes the known-stricter built-in checks; genuinely
      invalid documents still report errors.

      .. important::

         Strict mode is the default. Enable lenient mode only when you
         deliberately need libxml2/lxml compatibility for trusted workflows.

   .. method:: set_enforce_qname_length_facets(enforce: bool) -> None

      Configure whether length facets on QName/NOTATION types are enforced.
      Enabled by default. See `W3C Bug #4009
      <https://www.w3.org/Bugs/Public/show_bug.cgi?id=4009>`_.

ValidationError
---------------

.. class:: ValidationError

   A single XSD validation error.

   .. attribute:: message
      :type: str

   .. attribute:: line
      :type: int | None

   .. attribute:: column
      :type: int | None

   .. code-block:: python

      errors = validator.validate_str("<age>-5</age>")
      for err in errors:
          print(f"Line {err.line}, Col {err.column}: {err.message}")
          print(repr(err))  # ValidationError('...', line=1, column=1)
          print(str(err))   # "1:1: ..."

XmlWriter
---------

.. class:: XmlWriter()

   An imperative XML builder for constructing XML fragments without a DOM.

   .. code-block:: python

      from pyuppsala import XmlWriter

      w = XmlWriter()
      w.write_declaration()
      w.start_element("root")
      w.text("hello")
      w.end_element("root")
      print(w.to_string())
      # <?xml version="1.0" encoding="UTF-8"?><root>hello</root>

   .. note::

      Element names, attribute names, and processing-instruction targets are
      written verbatim into the output, so they are validated as well-formed XML
      names. ``start_element``, ``end_element``, ``empty_element``,
      ``empty_element_expanded`` (including their *attrs* names), and
      ``processing_instruction`` raise :class:`ValueError` on an invalid name or
      target (for example one containing whitespace, quotes, or markup
      delimiters). ``processing_instruction`` also rejects the reserved ``xml``
      target. This prevents malformed or injected markup in the serialized
      output.

   .. method:: write_declaration() -> None

      Write ``<?xml version="1.0" encoding="UTF-8"?>``.

   .. method:: write_declaration_full(version="1.0", encoding=None, standalone=None) -> None

      Write an XML declaration with custom parameters.

      .. code-block:: python

         w = XmlWriter()
         w.write_declaration_full("1.0", encoding="ISO-8859-1", standalone=True)
         # <?xml version="1.0" encoding="ISO-8859-1" standalone="yes"?>

   .. method:: start_element(name, attrs=None) -> None

      Start an element. *attrs* is an optional list of ``(name, value)`` tuples.
      Raises :class:`ValueError` if *name* or any attribute name is not a valid
      XML name.

      .. code-block:: python

         w = XmlWriter()
         w.start_element("div", [("class", "container"), ("id", "main")])
         w.text("content")
         w.end_element("div")
         print(w.to_string())
         # '<div class="container" id="main">content</div>'

   .. method:: end_element(name: str) -> None

      Close the element. Raises :class:`ValueError` if *name* is not a valid XML
      name.

   .. method:: empty_element(name, attrs=None) -> None

      Write a self-closing element: ``<name/>``. Raises :class:`ValueError` if
      *name* or any attribute name is not a valid XML name.

      .. code-block:: python

         w = XmlWriter()
         w.empty_element("br")
         w.empty_element("img", [("src", "photo.jpg"), ("alt", "Photo")])
         print(w.to_string())
         # '<br/><img src="photo.jpg" alt="Photo"/>'

   .. method:: empty_element_expanded(name, attrs=None) -> None

      Write an expanded empty element: ``<name></name>``. Raises
      :class:`ValueError` if *name* or any attribute name is not a valid XML
      name.

      .. code-block:: python

         w = XmlWriter()
         w.empty_element_expanded("script", [("src", "app.js")])
         print(w.to_string())
         # '<script src="app.js"></script>'

   .. method:: text(content: str) -> None

      Write text content (auto-escaped).

      .. code-block:: python

         w = XmlWriter()
         w.start_element("p")
         w.text("Price: 5 < 10 & tax > 0")
         w.end_element("p")
         print(w.to_string())
         # "<p>Price: 5 &lt; 10 &amp; tax &gt; 0</p>"

   .. method:: cdata(content: str) -> None

      Write a CDATA section.

      .. code-block:: python

         w = XmlWriter()
         w.start_element("script")
         w.cdata("if (a < b && c > d) { }")
         w.end_element("script")
         print(w.to_string())
         # "<script><![CDATA[if (a < b && c > d) { }]]></script>"

   .. method:: comment(content: str) -> None

      Write a comment.

      .. code-block:: python

         w = XmlWriter()
         w.comment(" This is a comment ")
         print(w.to_string())  # "<!-- This is a comment -->"

   .. method:: processing_instruction(target, data=None) -> None

      Write a processing instruction. Raises :class:`ValueError` if *target* is
      not a valid XML name or is the reserved ``xml`` target.

      .. code-block:: python

         w = XmlWriter()
         w.processing_instruction("xml-stylesheet", 'type="text/xsl" href="style.xsl"')
         print(w.to_string())
         # '<?xml-stylesheet type="text/xsl" href="style.xsl"?>'

   .. method:: raw(xml: str) -> None

      Write raw XML content (not escaped).

      .. important::

         ``raw()`` bypasses all escaping. Use it only with already-validated,
         trusted XML fragments. For untrusted text, use :meth:`text` or normal
         element/attribute writer methods.

      .. code-block:: python

         w = XmlWriter()
         w.start_element("root")
         w.raw("<already>escaped &amp; ready</already>")
         w.end_element("root")

   .. method:: to_string() -> str

      Return the accumulated XML as a string.

   .. method:: to_bytes() -> bytes

      Return the accumulated XML as bytes.

      .. code-block:: python

         w = XmlWriter()
         w.start_element("root")
         w.end_element("root")
         data = w.to_bytes()
         print(type(data))  # <class 'bytes'>

   **Protocols**

   - ``len(writer)`` returns the number of bytes written so far.
   - ``bool(writer)`` is ``True`` if any content has been written.
   - ``str(writer)`` returns :meth:`to_string`.

   .. code-block:: python

      w = XmlWriter()
      print(bool(w))  # False
      print(len(w))   # 0

      w.start_element("root")
      w.end_element("root")
      print(bool(w))  # True
      print(len(w))   # 13

Xslt
----

.. class:: Xslt(stylesheet_xml, *, exslt=True, max_depth=None)

   A compiled XSLT 1.0 stylesheet.

   :param stylesheet_xml: XSLT stylesheet source text.
   :param exslt: Enable the supported EXSLT extension-function library.
       Defaults to ``True`` for lxml compatibility.
   :param max_depth: Maximum template-activation recursion depth. Defaults to
       :data:`DEFAULT_MAX_XSLT_DEPTH`.

   .. important::

      Stylesheets should be trusted application configuration. The stylesheet
      and source document are parsed with the native parser's safe resource
      defaults, and XSLT recursion is capped by :data:`DEFAULT_MAX_XSLT_DEPTH`
      unless you explicitly raise ``max_depth``. Set ``exslt=False`` when you do
      not need EXSLT compatibility.

   Both methods accept ``parameters`` (an ordered dictionary of XPath expression
   strings or literal tokens returned by ``Xslt.strparam(text)``)
   and ``string_parameters`` (a dictionary of literal strings). Supplying the
   same name in both dictionaries raises ``ValueError``. Values apply only to
   the current invocation; concurrent calls do not share parameter values.

   Expressions use the source document root and stylesheet namespace bindings,
   preserving XPath types, including source node sets. Expressions can refer to
   literal arguments and earlier expression arguments, but not stylesheet globals.
   Literal values (including ``string_parameters``) are bound before expressions. Names can be unprefixed,
   prefixed using stylesheet bindings, or in ``{namespace}local`` form.
   Unused expressions are still evaluated and can raise errors, but unused
   values and arguments naming ``xsl:variable`` do not override declarations.

   .. method:: transform(source_xml: str, *, parameters=None, string_parameters=None) -> str

      Apply the compiled stylesheet to a source XML string and return the
      serialized result.

      .. code-block:: python

         from pyuppsala import Xslt

         sheet = Xslt(stylesheet_xml, exslt=False)
         result = sheet.transform("<root/>")

   .. method:: transform_document(document: Document, *, parameters=None, string_parameters=None) -> str

      Apply the compiled stylesheet directly to a parsed :class:`Document`
      and return the serialized result.

      Unlike :meth:`transform`, this never serializes or re-parses the
      source: the stylesheet runs over the document's live DOM. For a large
      document (for example a 100 MB SAML aggregate) that removes one full
      serialization and one full parse per transform, plus the corresponding
      transient memory. The document is prepared for XPath as a side effect
      (as by :meth:`Document.prepare_xpath`) but is not otherwise mutated.

      Note that the document path exposes the *whole* document to the engine,
      including any DOCTYPE and document-level comments or processing
      instructions, whereas :meth:`transform` sees exactly the string it is
      given. The :class:`pyuppsala.etree.XSLT` facade picks between the two
      automatically and only uses this path when the results are identical.

      .. versionadded:: 0.10.0

XsdRegex
--------

.. class:: XsdRegex(pattern, *, max_depth=None)

   XSD regular expression pattern matcher. XSD regexes are implicitly
   anchored -- they must match the **entire** input string.

   :param max_depth: Maximum group-nesting depth applied at compile
       time. Defaults to :data:`DEFAULT_MAX_REGEX_GROUP_DEPTH`.

   .. important::

      ``max_depth=None`` uses :data:`DEFAULT_MAX_REGEX_GROUP_DEPTH`; raise it
      only for trusted patterns. Use :meth:`is_match`'s ``max_steps`` to tighten
      or, for trusted input, explicitly relax the per-match backtracking budget.

   Supported features: alternation (``|``), grouping, quantifiers
   (``*``, ``+``, ``?``, ``{n}``, ``{n,m}``), character classes with
   subtraction (``[a-z-[aeiou]]``), Unicode category escapes
   (``\p{Lu}``), Unicode block escapes (``\p{IsBasicLatin}``),
   multi-char escapes (``\d``, ``\s``, ``\w``, ``\i``, ``\c``).

   :param pattern: An XSD regex pattern string.
   :raises ValueError: If the pattern is invalid.

   .. code-block:: python

      from pyuppsala import XsdRegex

      # Email-like pattern
      email = XsdRegex(r"[a-zA-Z0-9._%+\-]+@[a-zA-Z0-9.\-]+\.[a-zA-Z]{2,}")
      print(email.is_match("user@example.com"))  # True
      print(email.is_match("not-an-email"))       # False

   .. method:: is_match(input, *, max_steps=None) -> bool

      Test whether *input* fully matches the pattern.

      :param max_steps: Maximum backtracking steps. Defaults to
          :data:`DEFAULT_MAX_REGEX_STEPS`. Returns ``False`` when the
          cap is reached, preventing catastrophic-backtracking ReDoS.

      .. important::

         ``max_steps=None`` uses :data:`DEFAULT_MAX_REGEX_STEPS`. Do not let
         untrusted users raise this value; lowering it is safe when you want a
         stricter per-match CPU budget.

      .. code-block:: python

         # US ZIP code
         zip_re = XsdRegex(r"[0-9]{5}(-[0-9]{4})?")
         print(zip_re.is_match("12345"))       # True
         print(zip_re.is_match("12345-6789"))  # True
         print(zip_re.is_match("abcde"))       # False

   .. attribute:: pattern
      :type: str

      The original pattern string.

      .. code-block:: python

         regex = XsdRegex(r"\d{3}-\d{4}")
         print(regex.pattern)  # "\\d{3}-\\d{4}"
