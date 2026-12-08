# ADR 0007: Compact-DOM zero-materialization bindings and x86_64 fast paths

## Status

Accepted (shipped in `pyuppsala 0.13.2` with `uppsala 0.12.2` from crates.io)

## Context

`uppsala`'s compact flat-arena DOM and streaming 64-byte AVX2 parser reduced raw XML
parsing time on the 7.1 MB SWAMID SAML aggregate (`swamid-2.0-test.xml`, 1,032
entities, 44,823 nodes) from ~59 ms to ~10.5 ms. However, profiling `pyuppsala`'s
`etree` layer immediately after switching to the compact-arena `uppsala` showed
that almost every non-parse operation remained binding-bound rather than
engine-bound:

- **Pervasive `view_cache` materialization**: binding calls invoked
  `Document::node_kind` and `Document::element`, lazily materializing 216-byte
  `NodeKind` views on every read. In `benchmarks/memstages.py`, evaluating a
  single `//EntityDescriptor` XPath jumped RSS by +22 MiB purely from
  materializing views.
- **Input copying and GIL-held UTF-8 validation**: `Document::new`,
  `Document::from_bytes`, and `parse_many` copied megabytes of immutable Python
  `bytes`/`str` input into Rust `String`/`Vec<u8>` buffers and ran UTF-8
  validation under the GIL.
- **Per-call Python subclassing, RefCell borrow checks, and weakref churn**:
  `_Element` and `_DocHolder` were Python subclasses over non-frozen PyO3
  classes; every hot access (`.tag`, `len(el)`, `iter(el)`, `__next__`,
  `.get()`) paid `std::sync::Mutex::lock`, two PyO3 `PyClassBorrowChecker`
  refcount updates, `Arc::clone`/`drop`, linear tag-intern scans, and
  `PyWeakrefReference` creation/sweeping on cache misses.
- **Over-fetching iterators and pure-Python ElementPath**:
  `ProxyDescendantIterator` hard-coded `BATCH_SIZE = 128`, causing find-first
  calls (`next(e.iter(tag))`) to scan the rest of the subtree looking for 127
  nonexistent matches. Simple attribute-predicate `findall` queries executed
  thousands of Python-to-Rust FFI calls in `_elementpath.py`.
- **Serialization overhead**: `write_node_to_with_options` bypassed the compact
  serializer, `write_compact_node_to` wrote through `&mut dyn fmt::Write`
  (~500k virtual calls per 7.1 MB document), `tostring` ran a full 44,823-node
  bare-name check and a second-pass ASCII character-reference rewrite, and
  standalone fragment serialization scanned `open_tag_end` and `memmove`d every
  element to splice inherited `xmlns` declarations.
- **Double mutable-DOM copying during aggregation**: `build_aggregate`
  (`copy.deepcopy(e)` followed by `agg.append(...)`) performed two full
  44,822-node mutable DOM deep copies with ~400k heap allocations plus a
  full-subtree proxy-repoint walk.

## Decision

Keep the `lxml.etree`-compatible surface and all existing security limits
unchanged, while eliminating materialization, copies, lock atomics, and Python
frame transitions across both `pyuppsala` and the underlying `uppsala` compact
DOM:

### 1. Zero-copy immutable Python input backing and AVX2 UTF-8 validation (`src/fast.rs`, `src/lib.rs`)

- Extend `OwnedDoc`'s `self_cell` owner from `String` to `InputBacking`, which
  can retain either an owned `String` or an immutable `Py<PyBytes>` /
  `Py<PyString>` (borrowing its UTF-8 buffer via the Stable ABI
  `PyUnicode_AsUTF8AndSize` / `PyBytes::as_bytes`).
- Strip UTF-8 BOMs by pointer offset without copying. Run runtime-dispatched
  64-byte unrolled AVX2 ASCII-fast UTF-8 validation (`validate_utf8_fast`,
  resuming AVX2 after short non-ASCII runs) with the GIL released.
- Add single-call native `etree_fromstring`, `etree_fromstring_many`, and
  `etree_create_element` entry points for default-option `etree` calls in
  `python/pyuppsala/etree.py`.

### 2. GIL-aware `DocLock<T>` (`src/fast.rs`)

- Replace `Mutex<OwnedDoc>` with `DocLock<OwnedDoc>`.
- While `detached_active == 0` (no thread is accessing this document inside
  `py.detach`), GIL-holding calls acquire `read_gil` / `write_gil` with a
  single `Acquire` load (~0.3 ns on x86_64, zero atomic RMWs, zero
  `pthread_mutex_lock`).
- Detached access is type-enforced through `DocLock::enter_detached(&arc, py)`,
  which increments `detached_active` while holding the GIL before releasing it
  and decrements on drop. While `detached_active > 0`, both GIL and detached
  threads serialize through an atomic reader/writer lock with a `Condvar`.

### 3. Frozen, freelist-pooled native `_Element` and `_DocHolderBase` (`src/lib.rs`, `python/pyuppsala/etree.py`)

- Expose `_Element` (`freelist = 4096`), `_DocHolderBase`,
  `ProxyChildIterator`, `ProxyDescendantIterator` (`freelist = 1024`), and
  `_EmptyIterator` directly as `#[pyclass(frozen)]` native types rather than
  Python subclasses. Cold `_Element` methods dispatch through a registered
  `PyOnceLock` table (`_register_element_cold_methods`).
- Replace `PyWeakrefReference` entries in the identity proxy cache with
  non-owning `*mut PyObject` slots cleared directly in `ElementBase::drop`
  via `Py<DocHolderBase>::get()` (no `Python::attach`, no runtime borrow
  checks, no dead-weakref tombstones). Cache hits verify `Py_REFCNT(ptr) > 0`
  before `Py_INCREF` so dying objects are never resurrected.
- Replace linear tag interning with an open-addressed hash table keyed by
  `(ns_id, local_name)`. Add a `(parent_id, mut_gen)` cached `nsmap` dict with
  interned prefix/URI `PyString`s.
- Return a singleton `_EmptyIterator` from `__iter__` on leaf elements and
  from `iter(tag)` when the target namespace URI is absent from a compact
  document.

### 4. Zero-materialization compact DOM reads, adaptive iterators, XPath, and ElementPath

- Expose zero-materialization read helpers on `uppsala::Document`
  (`node_kind_tag_of`, `element_ns_id_and_local`, `resolve_namespace_id`,
  `get_attribute_exact`, `for_each_attribute`, `for_each_ns_decl`,
  `has_own_ns_decls`, `content_child_count`, `first_content_child`,
  `next_content_sibling`, `prev_content_sibling`, `compact_subtree_range`,
  `compact_scan_next`, `compact_scan_batch`, `find_elements_by_tag_and_attr`),
  plus a `FLAG_HAS_CONTENT_CHILD` bit on `CompactNode` for O(1) leaf checks.
- Change `ProxyDescendantIterator` to adaptive batching (`1 -> 16 -> 128`) over
  contiguous pre-order `CompactTree` slices and zero-alloc `Py<PyString>` tag
  slicing so `next(el.iter(tag))` stops on the first match.
- Add a contiguous `CompactTree` slice loop with pre-resolved `ns_id: u16` and
  single bulk visit-budget charging to `uppsala::xpath`'s descendant step, and
  add `XPathEvaluator::evaluate_etree` to return `_Element` proxies and scalar
  `str`s directly without creating intermediate `Node` objects. Cache
  one-shot `XPathEvaluator` instances by `(MAX_XPATH_NODE_VISITS, namespaces)`
  in `etree.py`.
- Add a zero-alloc native ElementPath parser (`parse_fast_element_path`) for
  common `.//tag[@attr='val']` and child/descendant tag queries in
  `_Element.find`, `findall`, and `findtext`, falling back to `_elementpath.py`
  for complex paths.

### 5. Iterative `FastBuf` + AVX2/LUT compact byte serializer

- Add a monomorphized, iterative, register-resident `FastBuf` compact byte
  serializer (`write_node_standalone_bytes` / `write_compact_subtree_avx2`) in
  `uppsala` that:
  - eliminates `&mut dyn fmt::Write` virtual dispatch and tree recursion;
  - uses 256-byte L1-resident LUTs for short strings (`< 32` bytes) and an
    inlined 64-byte unrolled AVX2 escape loop for long text runs (e.g. Base64
    X.509 certificates);
  - injects inherited ancestor `xmlns` declarations directly into the root
    start tag without `open_tag_end` / `memmove`;
  - emits inline ASCII decimal character references (`&#NNN;`) in a single pass.
- Add `etree_tostring` in `pyuppsala` using `Document::can_have_bare_name_under_default_ns()`
  to skip the full-tree bare-name scan on namespace-aware compact documents in
  O(1).

### 6. Compact-to-compact aggregation and O(1) Copy-on-Write `deepcopy`

- Add owned-string bit flags on `CompactTree`, `Document::create_compact_root_element`,
  `Document::clone_subtree_as_document`, `Document::clone_as_static`, and
  transactional `Document::import_subtree_with_ns` with specialized
  `BulkMode::SourceRange` and `BulkMode::WholeOwned` flat rebase loops,
  zero-alloc `intern_namespace_str`, and borrowed `inherited_ns_nearest_first`.
  If an import targets a parent with an active non-empty default namespace and
  the imported root does not establish its own default namespace, compact
  import returns `None` and falls back to the mutable DOM so default-namespace
  serialization semantics remain exact.
- Wrap `OwnedDoc`'s `DocCell` in `Arc<DocCell>` for O(1) Copy-on-Write
  standalone root `deepcopy`, materializing on first write (`Arc::strong_count > 1`).
- Use an O(1) `repoint_subtree` fast path in `_Element.append` when the source
  holder has a single live proxy (`live_count == 1`), and skip detaching from
  dying temporary holders (`Py_REFCNT == 1`) so `agg.append(copy.deepcopy(e))`
  never triggers COW materialization.

### Soundness Invariants

- All `UnsafeCell` fields on frozen PyO3 types (`ElementBase`, `DocHolderBase`,
  `ProxyChildIterator`, `ProxyDescendantIterator`) are accessed exclusively
  while holding the Python GIL (proven by `Python<'_>` or CPython `tp_dealloc`)
  and never held across re-entrant Python callbacks.
- `DocLock<T>`'s non-atomic fast path is only taken when `detached_active == 0`
  under the GIL; any detached access must hold a `DetachedDoc<T>` guard created
  before `py.detach`.
- `InputBacking::PyBytes` / `PyStr` only wrap strictly immutable Python objects
  whose UTF-8 validity is verified prior to constructing `OwnedDoc`, and PyO3's
  `Py<T>` keeps the buffer alive for the lifetime of `DocCell` (including when
  shared across COW clones via `Arc<DocCell>`).
- Runtime AVX2 dispatch (`is_x86_feature_detected!("avx2")`) keeps portable
  scalar/SSE2 fallbacks intact for non-AVX2 x86_64 and non-x86_64 targets.

## Consequences

Measured on x86_64 Linux (Intel Core Ultra 7 155H, 8 vCPUs, AVX2), CPython
3.14.9, `lxml 6.1.1`, release fat-LTO build (`.venv/bin/maturin develop --release`),
on `swamid-2.0-test.xml` (7,112,577 bytes, 1,032 entities, 44,823 nodes):

- **`benchmarks/etree_bench.py` (`taskset -c 0 --budget 0.5`)** — every measured
  operation now outperforms `lxml`:
  - `parse_aggregate`: 59.249 ms -> **9.300 ms** (6.4x vs baseline, 10.9x vs lxml)
  - `parse_entities`: 40.391 ms -> **11.999 ms** (3.4x vs baseline, 8.7x vs lxml)
  - `iter_entitydescriptor`: 9.901 ms -> **0.801 ms** (12.4x vs baseline, 9.4x vs lxml)
  - `has_tag_per_entity`: 13.929 ms -> **1.726 ms** (8.1x vs baseline, 6.8x vs lxml)
  - `with_entity_attributes`: 11.548 ms -> **1.283 ms** (9.0x vs baseline, 8.1x vs lxml)
  - `with_tree`: 73.389 ms -> **28.624 ms** (2.6x vs baseline, 2.1x vs lxml)
  - `findall_predicate`: 0.706 ms -> **0.049 ms** (14.4x vs baseline, 10.1x vs lxml)
  - `xpath_ns`: 5.462 ms -> **1.069 ms** (5.1x vs baseline, 7.2x vs lxml)
  - `tostring_whole`: 38.102 ms -> **10.922 ms** (3.5x vs baseline, 3.5x vs lxml)
  - `tostring_per_entity`: 43.567 ms -> **11.154 ms** (3.9x vs baseline, 3.7x vs lxml)
  - `build_aggregate`: 106.880 ms -> **23.394 ms** (4.6x vs baseline, 4.7x vs lxml)
  - `nsmap_per_entity`: 1.441 ms -> **0.369 ms** (3.9x vs baseline, 2.4x vs lxml)
  - `attr_get`: 0.432 ms -> **0.239 ms** (1.8x vs baseline, 1.7x vs lxml)
- **`benchmarks/parallel_bench.py`** (1,032 entity docs, 7.3 MB):
  - `parse_many(max_threads=8)`: 17.8 ms -> **4.0 ms** (25x vs sequential lxml)
  - `etree.fromstring_many(auto)`: 19.6 ms -> **4.4 ms** (23x vs sequential lxml)
- **`benchmarks/memstages.py`**:
  - `parse (fromstring)` peak VmHWM dropped from 84 MiB to **53 MiB** (+6 MiB parse delta).
  - `xpath //EntityDescriptor` delta dropped from +22 MiB (path-only `view_cache`
    materialization) to **+2 MiB**.
  - `tostring` RSS dropped from 91 MiB to **72 MiB**; XSLT peak VmHWM dropped
    from 204 MiB to **178 MiB**.
- **Compatibility and maintenance tradeoffs**:
  - All 573 pyuppsala pytest tests (including lxml differential and native
    serialization byte-identity tests) and uppsala release unit tests pass,
    with zero clippy warnings (`-D warnings`).
  - `_Element` and `_DocHolder` are no longer Python subclasses, so Python-level
    monkey-patching of `_Element` is not supported (matching lxml's C-extension
    `_Element`).
  - `DocLock`'s GIL fast path assumes standard GIL-enabled CPython (`abi3-py310`);
    a future free-threaded (`Py_GIL_DISABLED`) build must gate the non-atomic
    fast path off so all accesses use the atomic RwLock path.
  - Because `pyuppsala` relies on the compact-DOM and serialization APIs
    released in `uppsala 0.12.2`, `Cargo.toml` requires `uppsala = "0.12.2"`
    from crates.io.

## Alternatives Considered

### Keep Python `_Element` / `_DocHolder` subclasses and optimize only `uppsala`

Benchmarking `../uppsala` alone showed that while parsing jumped to 10.5 ms,
traversal (`with_tree` 69.7 ms), serialization (`tostring_whole` 36.3 ms),
aggregation (`build_aggregate` 103.1 ms), and XPath memory (+22 MiB) remained
bound by PyO3/Python wrapper overhead and `view_cache` materialization.

### Serialize unmutated documents by copying raw input bytes verbatim

Copying raw source bytes would be faster still for untouched inputs, but would
diverge from canonical XML serialization whenever inputs contain single-quoted
attributes, non-standard attribute whitespace, unnormalized empty tags, or
character references. The iterative `FastBuf` + AVX2/LUT serializer preserves
byte-for-byte canonical serialization semantics while reaching ~1.1 GB/s.

### Use `PyWeakrefReference` callbacks to clear proxy cache slots

Weakref callbacks execute Python/C callback machinery on every element
deallocation and still allocate a separate weakref object per proxy. Clearing
raw-pointer slots directly inside `ElementBase::drop` avoids both the weakref
allocation and callback dispatch while preserving exact `root[0] is root[0]`
identity semantics.

## References

- [ADR 0001: Keep etree performance hot paths in native Rust](0001-etree-native-performance-hot-paths.md)
- [ADR 0003: Zero-copy retained-input documents (drop into_static on parse)](0003-zero-copy-retained-input-documents.md)
- [ADR 0006: Replace native document capsules with an owned XML boundary](0006-owned-xml-extension-boundary.md)
- `src/fast.rs`, `src/lib.rs`, `python/pyuppsala/etree.py`
- `../uppsala`: `src/compact.rs`, `src/dom.rs`, `src/simd.rs`, `src/xpath.rs`
