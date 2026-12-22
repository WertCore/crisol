/*
 * The DOM a compiled program sees (M16, D-468): document, Node, Element, Text, Event and the rest,
 * over the crisol-tree document the runtime holds. Compiled into a program that names `document`,
 * ahead of the program's own code.
 *
 * The tree lives in Rust and is reached through one native, `__crisol_dom(operation, a, b, c)`,
 * which this file takes off the global object before the program runs. Nodes are named by opaque
 * integer handles (ROADMAP 3.1); this file keeps the one wrapper object per handle, so a node is
 * always the same JavaScript object, and everything JavaScript-valued the DOM holds - wrappers,
 * listeners, expandos, styles - is an ordinary object the collector traces.
 *
 * Kept free of regular-expression literals and of names that would link other built-ins.
 */
(function () {
  'use strict';
  const N = globalThis.__crisol_dom;
  delete globalThis.__crisol_dom;
  if (typeof N !== 'function') return;

  // The operations: kept in step with runtime/abi/src/dom.rs.
  const DOCUMENT = 0, CREATE_ELEMENT = 1, CREATE_TEXT = 2, KIND = 3, TAG = 4, PARENT = 5,
    FIRST = 6, LAST = 7, NEXT = 8, PREVIOUS = 9, APPEND = 10, INSERT_BEFORE = 11, REMOVE = 12,
    TEXT = 13, SET_TEXT = 14, ATTRIBUTE = 15, SET_ATTRIBUTE = 16, REMOVE_ATTRIBUTE = 17,
    SET_DISPATCHER = 18, NOW = 19;
  const HIERARCHY_REQUEST = 1;

  const XHTML = 'http://www.w3.org/1999/xhtml';
  const SVG = 'http://www.w3.org/2000/svg';
  const MATHML = 'http://www.w3.org/1998/Math/MathML';

  // The token only this file can pass a constructor, so `new Node()` is the TypeError it is in a
  // browser while the wrappers are still made by their classes.
  const KEY = {};
  // Handle -> wrapper: the identity map. Strong, so a node's expandos live as long as the program.
  const wrappers = new Map();
  const ROOT = N(DOCUMENT);
  let documentObject = null;

  function illegal() {
    throw new TypeError('Illegal constructor');
  }

  // ASCII lowercase, as the DOM and HTML standards define it: only A–Z change, so the result has
  // the same length and offsets as the input (`toLowerCase` folds other letters too, and can change
  // the length — offsets found in its result would not point into the original).
  function lower(text) {
    return text.replace(/[A-Z]+/g, (run) => run.toLowerCase());
  }

  function isAsciiAlpha(code) {
    return (code >= 65 && code <= 90) || (code >= 97 && code <= 122);
  }

  // A valid element local name (DOM §1.1 "valid element local name"): starting with an ASCII
  // letter, anything but ASCII whitespace, NUL, `/` and `>`; otherwise `:`, `_` or a non-ASCII
  // code point first, then only ASCII alphanumerics, `-`, `.`, `:`, `_` and non-ASCII.
  function isValidElementName(name) {
    if (name.length === 0) return false;
    const first = name.charCodeAt(0);
    if (isAsciiAlpha(first)) {
      for (let i = 1; i < name.length; i++) {
        const code = name.charCodeAt(i);
        if (isSpace(code) || code === 0 || code === 47 || code === 62) return false;
      }
      return true;
    }
    if (!(first === 58 || first === 95 || first >= 0x80)) return false;
    for (let i = 1; i < name.length; i++) {
      const code = name.charCodeAt(i);
      const ok = isAsciiAlpha(code) || (code >= 48 && code <= 57) || code === 45 || code === 46 ||
        code === 58 || code === 95 || code >= 0x80;
      if (!ok) return false;
    }
    return true;
  }

  // A valid attribute local name or namespace prefix (DOM §1.1): non-empty, no ASCII whitespace,
  // NUL, `/`, `=` or `>`. crisol also refuses `"`, `'` and `<`, which the standard allows: a name is
  // written into serialised markup unescaped, and those would let it end its own attribute.
  function isValidAttributeName(name) {
    if (name.length === 0) return false;
    for (let i = 0; i < name.length; i++) {
      const code = name.charCodeAt(i);
      if (isSpace(code) || code === 0 || code === 47 || code === 61 || code === 62 ||
        code === 34 || code === 39 || code === 60) return false;
    }
    return true;
  }

  function isSpace(code) {
    return code === 32 || code === 9 || code === 10 || code === 12 || code === 13;
  }

  // ASCII-whitespace split, as DOMTokenList and class attributes split.
  function splitSpaces(text) {
    const out = [];
    let start = -1;
    for (let i = 0; i <= text.length; i++) {
      const space = i === text.length || isSpace(text.charCodeAt(i));
      if (space) {
        if (start >= 0) out.push(text.slice(start, i));
        start = -1;
      } else if (start < 0) {
        start = i;
      }
    }
    return out;
  }

  const EXCEPTION_CODES = new Map([
    ['IndexSizeError', 1], ['HierarchyRequestError', 3], ['WrongDocumentError', 4],
    ['InvalidCharacterError', 5], ['NoModificationAllowedError', 7], ['NotFoundError', 8],
    ['NotSupportedError', 9], ['InvalidStateError', 11], ['SyntaxError', 12],
    ['InvalidModificationError', 13], ['NamespaceError', 14], ['InvalidAccessError', 15],
  ]);

  class DOMException extends Error {
    #name;
    constructor(message, name) {
      super(message === undefined ? '' : String(message));
      this.#name = name === undefined ? 'Error' : String(name);
    }
    get name() {
      return this.#name;
    }
    get code() {
      return EXCEPTION_CODES.get(this.#name) || 0;
    }
  }

  function fail(name, message) {
    throw new DOMException(message, name);
  }

  // ---- events -------------------------------------------------------------------------------

  let listenersOf, removeListener;

  class EventTarget {
    #listeners = null;
    addEventListener(type, callback, options) {
      if (callback === null || callback === undefined) return;
      type = String(type);
      let capture = false, once = false, passive = false;
      if (options !== null && typeof options === 'object') {
        capture = !!options.capture;
        once = !!options.once;
        passive = !!options.passive;
      } else {
        capture = !!options;
      }
      const list = this.#listeners || (this.#listeners = []);
      for (let i = 0; i < list.length; i++) {
        const l = list[i];
        if (l.type === type && l.callback === callback && l.capture === capture) return;
      }
      list.push({ type, callback, capture, once, passive, removed: false });
    }
    removeEventListener(type, callback, options) {
      type = String(type);
      const capture = options !== null && typeof options === 'object' ? !!options.capture : !!options;
      const list = this.#listeners;
      if (!list) return;
      for (let i = 0; i < list.length; i++) {
        const l = list[i];
        if (l.type === type && l.callback === callback && l.capture === capture) {
          l.removed = true;
          list.splice(i, 1);
          return;
        }
      }
    }
    dispatchEvent(event) {
      return dispatch(this, event);
    }
    static {
      listenersOf = (target) => target.#listeners;
      removeListener = (target, record) => {
        record.removed = true;
        const list = target.#listeners;
        const at = list ? list.indexOf(record) : -1;
        if (at >= 0) list.splice(at, 1);
      };
    }
  }

  // An error thrown by a listener is reported, and dispatch carries on, as in a browser. This
  // host's report of an uncaught error ends the program, as a timer's or a frame callback's does
  // (D-461, D-465): it surfaces at the next microtask checkpoint.
  function report(error) {
    queueMicrotask(() => {
      throw error;
    });
  }

  function parentForEvent(target) {
    return target instanceof Node ? target.parentNode : null;
  }

  let dispatch, makeTrusted;

  class Event {
    #type = '';
    #bubbles = false;
    #cancelable = false;
    #composed = false;
    #initialized = false;
    #target = null;
    #currentTarget = null;
    #phase = 0;
    #stop = false;
    #stopImmediate = false;
    #canceled = false;
    #passive = false;
    #dispatching = false;
    #trusted = false;
    #path = [];
    #timeStamp = N(NOW);
    constructor(type, init) {
      if (arguments.length === 0) {
        throw new TypeError("Failed to construct 'Event': 1 argument required, but only 0 present.");
      }
      this.#type = String(type);
      if (init !== undefined && init !== null) {
        this.#bubbles = !!init.bubbles;
        this.#cancelable = !!init.cancelable;
        this.#composed = !!init.composed;
      }
      this.#initialized = true;
    }
    get type() { return this.#type; }
    get target() { return this.#target; }
    get srcElement() { return this.#target; }
    get currentTarget() { return this.#currentTarget; }
    get eventPhase() { return this.#phase; }
    get bubbles() { return this.#bubbles; }
    get cancelable() { return this.#cancelable; }
    get composed() { return this.#composed; }
    get defaultPrevented() { return this.#canceled; }
    get isTrusted() { return this.#trusted; }
    get timeStamp() { return this.#timeStamp; }
    get returnValue() { return !this.#canceled; }
    set returnValue(value) {
      if (!value) this.preventDefault();
    }
    get cancelBubble() { return this.#stop; }
    set cancelBubble(value) {
      if (value) this.#stop = true;
    }
    composedPath() {
      return this.#dispatching ? this.#path.slice() : [];
    }
    stopPropagation() {
      this.#stop = true;
    }
    stopImmediatePropagation() {
      this.#stop = true;
      this.#stopImmediate = true;
    }
    preventDefault() {
      if (this.#cancelable && !this.#passive) this.#canceled = true;
    }
    initEvent(type, bubbles, cancelable) {
      if (this.#dispatching) return;
      this.#initialized = true;
      this.#stop = false;
      this.#stopImmediate = false;
      this.#canceled = false;
      this.#target = null;
      this.#type = String(type);
      this.#bubbles = !!bubbles;
      this.#cancelable = !!cancelable;
    }
    static {
      makeTrusted = (event) => {
        event.#trusted = true;
        return event;
      };
      // DOM 2.9 "dispatch", without shadow trees: the path is the target and its ancestors up to
      // the document; capture runs from the top down to the target, then the target's own
      // capturing listeners, its non-capturing ones, and the bubble back up.
      dispatch = (target, event) => {
        if (!(target instanceof EventTarget)) throw new TypeError('Illegal invocation');
        if (!(#type in event)) {
          throw new TypeError("Failed to execute 'dispatchEvent': parameter 1 is not of type 'Event'.");
        }
        if (event.#dispatching || !event.#initialized) {
          fail('InvalidStateError', 'The event is already being dispatched.');
        }
        event.#dispatching = true;
        event.#target = target;
        const path = [target];
        for (let node = parentForEvent(target); node !== null; node = parentForEvent(node)) {
          path.push(node);
        }
        event.#path = path;
        for (let i = path.length - 1; i >= 0; i--) {
          event.#phase = i === 0 ? 2 : 1;
          invoke(path[i], event, true);
        }
        for (let i = 0; i < path.length; i++) {
          if (i === 0) {
            event.#phase = 2;
          } else {
            if (!event.#bubbles) continue;
            event.#phase = 3;
          }
          invoke(path[i], event, false);
        }
        event.#phase = 0;
        event.#currentTarget = null;
        event.#path = [];
        event.#dispatching = false;
        event.#stop = false;
        event.#stopImmediate = false;
        return !event.#canceled;
      };
      const invoke = (current, event, capturing) => {
        if (event.#stop) return;
        event.#currentTarget = current;
        const list = listenersOf(current);
        if (!list || list.length === 0) return;
        // A listener added during dispatch is not run by it; one removed during it is not run.
        const snapshot = list.slice();
        for (let i = 0; i < snapshot.length; i++) {
          const listener = snapshot[i];
          if (listener.removed || listener.type !== event.#type) continue;
          if (capturing ? !listener.capture : listener.capture) continue;
          if (listener.once) removeListener(current, listener);
          if (listener.passive) event.#passive = true;
          try {
            const callback = listener.callback;
            if (typeof callback === 'function') {
              callback.call(current, event);
            } else {
              const handle = callback.handleEvent;
              if (typeof handle !== 'function') throw new TypeError('handleEvent is not a function');
              handle.call(callback, event);
            }
          } catch (error) {
            report(error);
          }
          event.#passive = false;
          if (event.#stopImmediate) break;
        }
      };
    }
  }
  Event.NONE = 0;
  Event.CAPTURING_PHASE = 1;
  Event.AT_TARGET = 2;
  Event.BUBBLING_PHASE = 3;

  class CustomEvent extends Event {
    #detail = null;
    constructor(type, init) {
      super(type, init);
      if (init !== undefined && init !== null && init.detail !== undefined) this.#detail = init.detail;
    }
    get detail() { return this.#detail; }
  }

  class UIEvent extends Event {
    #detail = 0;
    #view = null;
    constructor(type, init) {
      super(type, init);
      if (init !== undefined && init !== null) {
        if (init.detail !== undefined) this.#detail = Number(init.detail) | 0;
        if (init.view !== undefined) this.#view = init.view;
      }
    }
    get detail() { return this.#detail; }
    get view() { return this.#view; }
  }

  function initField(init, name, fallback, convert) {
    return init !== undefined && init !== null && init[name] !== undefined ? convert(init[name]) : fallback;
  }

  class MouseEvent extends UIEvent {
    #fields;
    constructor(type, init) {
      super(type, init);
      this.#fields = {
        screenX: initField(init, 'screenX', 0, Number), screenY: initField(init, 'screenY', 0, Number),
        clientX: initField(init, 'clientX', 0, Number), clientY: initField(init, 'clientY', 0, Number),
        button: initField(init, 'button', 0, Number), buttons: initField(init, 'buttons', 0, Number),
        ctrlKey: initField(init, 'ctrlKey', false, Boolean), shiftKey: initField(init, 'shiftKey', false, Boolean),
        altKey: initField(init, 'altKey', false, Boolean), metaKey: initField(init, 'metaKey', false, Boolean),
        relatedTarget: initField(init, 'relatedTarget', null, (v) => v),
      };
    }
    get screenX() { return this.#fields.screenX; }
    get screenY() { return this.#fields.screenY; }
    get clientX() { return this.#fields.clientX; }
    get clientY() { return this.#fields.clientY; }
    get x() { return this.#fields.clientX; }
    get y() { return this.#fields.clientY; }
    get button() { return this.#fields.button; }
    get buttons() { return this.#fields.buttons; }
    get ctrlKey() { return this.#fields.ctrlKey; }
    get shiftKey() { return this.#fields.shiftKey; }
    get altKey() { return this.#fields.altKey; }
    get metaKey() { return this.#fields.metaKey; }
    get relatedTarget() { return this.#fields.relatedTarget; }
    getModifierState(key) {
      const f = this.#fields;
      return (key === 'Control' && f.ctrlKey) || (key === 'Shift' && f.shiftKey) ||
        (key === 'Alt' && f.altKey) || (key === 'Meta' && f.metaKey);
    }
  }

  class PointerEvent extends MouseEvent {
    #pointerId;
    #pointerType;
    constructor(type, init) {
      super(type, init);
      this.#pointerId = initField(init, 'pointerId', 0, Number);
      this.#pointerType = initField(init, 'pointerType', '', String);
    }
    get pointerId() { return this.#pointerId; }
    get pointerType() { return this.#pointerType; }
  }

  class KeyboardEvent extends UIEvent {
    #fields;
    constructor(type, init) {
      super(type, init);
      this.#fields = {
        key: initField(init, 'key', '', String), code: initField(init, 'code', '', String),
        repeat: initField(init, 'repeat', false, Boolean), isComposing: initField(init, 'isComposing', false, Boolean),
        ctrlKey: initField(init, 'ctrlKey', false, Boolean), shiftKey: initField(init, 'shiftKey', false, Boolean),
        altKey: initField(init, 'altKey', false, Boolean), metaKey: initField(init, 'metaKey', false, Boolean),
      };
    }
    get key() { return this.#fields.key; }
    get code() { return this.#fields.code; }
    get repeat() { return this.#fields.repeat; }
    get isComposing() { return this.#fields.isComposing; }
    get ctrlKey() { return this.#fields.ctrlKey; }
    get shiftKey() { return this.#fields.shiftKey; }
    get altKey() { return this.#fields.altKey; }
    get metaKey() { return this.#fields.metaKey; }
  }

  class FocusEvent extends UIEvent {
    #relatedTarget;
    constructor(type, init) {
      super(type, init);
      this.#relatedTarget = initField(init, 'relatedTarget', null, (v) => v);
    }
    get relatedTarget() { return this.#relatedTarget; }
  }

  class InputEvent extends UIEvent {
    #data;
    #inputType;
    constructor(type, init) {
      super(type, init);
      this.#data = initField(init, 'data', null, (v) => (v === null ? null : String(v)));
      this.#inputType = initField(init, 'inputType', '', String);
    }
    get data() { return this.#data; }
    get inputType() { return this.#inputType; }
  }

  // ---- nodes --------------------------------------------------------------------------------

  let handleOf;

  class Node extends EventTarget {
    #h;
    constructor(key, h) {
      if (key !== KEY) illegal();
      super();
      this.#h = h;
      if (h !== 0) wrappers.set(h, this);
    }
    static {
      handleOf = (node) => node.#h;
    }
    get parentNode() {
      if (this === documentObject) return null;
      const h = this.#h;
      const parent = N(PARENT, h);
      if (parent) return wrap(parent);
      return h === ROOT ? documentObject : null;
    }
    get parentElement() {
      const parent = this.parentNode;
      return parent instanceof Element ? parent : null;
    }
    get firstChild() {
      if (this === documentObject) return wrap(ROOT);
      return wrapOrNull(N(FIRST, this.#h));
    }
    get lastChild() {
      if (this === documentObject) return wrap(ROOT);
      return wrapOrNull(N(LAST, this.#h));
    }
    get nextSibling() {
      if (this === documentObject || this.#h === ROOT) return null;
      return wrapOrNull(N(NEXT, this.#h));
    }
    get previousSibling() {
      if (this === documentObject || this.#h === ROOT) return null;
      return wrapOrNull(N(PREVIOUS, this.#h));
    }
    get childNodes() {
      const out = [];
      for (let child = this.firstChild; child !== null; child = child.nextSibling) out.push(child);
      out.item = itemOf;
      return out;
    }
    hasChildNodes() {
      return this.firstChild !== null;
    }
    get ownerDocument() {
      return this === documentObject ? null : documentObject;
    }
    get isConnected() {
      let node = this;
      while (node.parentNode !== null) node = node.parentNode;
      return node === documentObject;
    }
    getRootNode() {
      let node = this;
      while (node.parentNode !== null) node = node.parentNode;
      return node;
    }
    contains(other) {
      for (let node = other; node !== null && node !== undefined; node = node.parentNode) {
        if (node === this) return true;
      }
      return false;
    }
    isSameNode(other) {
      return this === other;
    }
    get nodeValue() {
      return null;
    }
    set nodeValue(value) {}
    get textContent() {
      return null;
    }
    set textContent(value) {}
    appendChild(child) {
      return insert(this, child, null);
    }
    insertBefore(child, reference) {
      return insert(this, child, reference === undefined ? null : reference);
    }
    removeChild(child) {
      if (!(child instanceof Node)) throw new TypeError("Failed to execute 'removeChild': parameter 1 is not of type 'Node'.");
      if (child.parentNode !== this) {
        fail('NotFoundError', 'The node to be removed is not a child of this node.');
      }
      N(REMOVE, this.#h, child.#h);
      return child;
    }
    replaceChild(child, old) {
      if (!(old instanceof Node)) throw new TypeError("Failed to execute 'replaceChild': parameter 2 is not of type 'Node'.");
      if (old.parentNode !== this) {
        fail('NotFoundError', 'The node to be replaced is not a child of this node.');
      }
      if (child === old) return old;
      insert(this, child, old);
      this.removeChild(old);
      return old;
    }
    cloneNode(deep) {
      return clone(this, !!deep);
    }
    normalize() {}
  }
  Node.ELEMENT_NODE = 1;
  Node.ATTRIBUTE_NODE = 2;
  Node.TEXT_NODE = 3;
  Node.CDATA_SECTION_NODE = 4;
  Node.PROCESSING_INSTRUCTION_NODE = 7;
  Node.COMMENT_NODE = 8;
  Node.DOCUMENT_NODE = 9;
  Node.DOCUMENT_TYPE_NODE = 10;
  Node.DOCUMENT_FRAGMENT_NODE = 11;

  function itemOf(index) {
    const node = this[index];
    return node === undefined ? null : node;
  }

  function wrapOrNull(h) {
    return h ? wrap(h) : null;
  }

  // The DOM's "pre-insert", for the node types this document has: an element or text node goes
  // into an element; nothing goes into a text node; the document keeps its one element.
  function insert(parent, child, reference) {
    if (!(child instanceof Node)) {
      throw new TypeError("Failed to execute 'insertBefore': parameter 1 is not of type 'Node'.");
    }
    if (reference !== null && !(reference instanceof Node)) {
      throw new TypeError("Failed to execute 'insertBefore': parameter 2 is not of type 'Node'.");
    }
    if (!(parent instanceof Element)) {
      fail('HierarchyRequestError', 'This node type does not support this method.');
    }
    if (child === documentObject || child.contains(parent)) {
      fail('HierarchyRequestError', 'The new child element contains the parent.');
    }
    const p = handleOf(parent), c = handleOf(child);
    let code;
    if (reference === null) {
      code = N(APPEND, p, c);
    } else {
      if (reference.parentNode !== parent) {
        fail('NotFoundError', 'The node before which the new node is to be inserted is not a child of this node.');
      }
      if (reference === child) return child;
      code = N(INSERT_BEFORE, p, c, handleOf(reference));
    }
    if (code === HIERARCHY_REQUEST) fail('HierarchyRequestError', 'The operation would yield an incorrect node tree.');
    else if (code !== 0) fail('NotFoundError', 'The reference node is not a child of this node.');
    return child;
  }

  function clone(node, deep) {
    if (node instanceof Text) return documentObject.createTextNode(node.data);
    if (!(node instanceof Element)) fail('NotSupportedError', 'This node cannot be cloned.');
    const copy = documentObject.createElementNS(node.namespaceURI, node.localName);
    const names = node.getAttributeNames();
    for (let i = 0; i < names.length; i++) copy.setAttribute(names[i], node.getAttribute(names[i]));
    if (deep) {
      for (let child = node.firstChild; child !== null; child = child.nextSibling) {
        copy.appendChild(clone(child, true));
      }
    }
    return copy;
  }

  class CharacterData extends Node {
    get data() {
      return N(TEXT, handleOf(this));
    }
    set data(value) {
      N(SET_TEXT, handleOf(this), value === null ? '' : String(value));
    }
    get length() {
      return this.data.length;
    }
    get nodeValue() {
      return this.data;
    }
    set nodeValue(value) {
      this.data = value;
    }
    get textContent() {
      return this.data;
    }
    set textContent(value) {
      this.data = value;
    }
    appendData(text) {
      this.data = this.data + String(text);
    }
    substringData(offset, count) {
      return this.data.substr(offset, count);
    }
    remove() {
      const parent = this.parentNode;
      if (parent !== null) parent.removeChild(this);
    }
  }

  class Text extends CharacterData {
    constructor(data, h) {
      if (data === KEY) {
        super(KEY, h);
      } else {
        super(KEY, N(CREATE_TEXT, data === undefined ? '' : String(data)));
      }
    }
    get nodeType() { return 3; }
    get nodeName() { return '#text'; }
    get wholeText() { return this.data; }
  }

  // ---- elements -----------------------------------------------------------------------------

  class Element extends Node {
    #ns;
    #local;
    #prefix;
    // The attributes in the order they were set, as [lowercased name, name as written]: the tree
    // stores id, class and style apart from the rest, and serialization needs the order.
    #order = [];
    #style = null;
    #classList = null;
    constructor(key, h, ns, local, prefix) {
      super(key, h);
      this.#ns = ns;
      this.#local = local;
      this.#prefix = prefix === undefined ? null : prefix;
    }
    get nodeType() { return 1; }
    get nodeName() { return this.tagName; }
    get tagName() {
      const name = this.#prefix === null ? this.#local : this.#prefix + ':' + this.#local;
      return this.#ns === XHTML ? name.toUpperCase() : name;
    }
    get localName() { return this.#local; }
    get namespaceURI() { return this.#ns; }
    get prefix() { return this.#prefix; }
    get id() {
      const value = this.getAttribute('id');
      return value === null ? '' : value;
    }
    set id(value) {
      this.setAttribute('id', value);
    }
    get className() {
      const value = this.getAttribute('class');
      return value === null ? '' : value;
    }
    set className(value) {
      this.setAttribute('class', value);
    }
    get classList() {
      return this.#classList || (this.#classList = new DOMTokenList(KEY, this, 'class'));
    }
    set classList(value) {
      this.classList.value = value;
    }
    get style() {
      return this.#style || (this.#style = new CSSStyleDeclaration(KEY, this));
    }
    set style(value) {
      this.style.cssText = value;
    }
    getAttribute(name) {
      return N(ATTRIBUTE, handleOf(this), lower(String(name)));
    }
    hasAttribute(name) {
      return this.getAttribute(name) !== null;
    }
    setAttribute(name, value) {
      name = String(name);
      if (!isValidAttributeName(name)) {
        fail('InvalidCharacterError', "'" + name + "' is not a valid attribute name.");
      }
      const key = lower(name);
      N(SET_ATTRIBUTE, handleOf(this), key, String(value));
      const order = this.#order;
      for (let i = 0; i < order.length; i++) if (order[i][0] === key) return;
      order.push([key, this.#ns === XHTML ? key : name]);
    }
    removeAttribute(name) {
      const key = lower(String(name));
      N(REMOVE_ATTRIBUTE, handleOf(this), key);
      const order = this.#order;
      for (let i = 0; i < order.length; i++) {
        if (order[i][0] === key) {
          order.splice(i, 1);
          return;
        }
      }
    }
    toggleAttribute(name, force) {
      const present = this.hasAttribute(name);
      if (present && force !== true) {
        this.removeAttribute(name);
        return false;
      }
      if (!present && force !== false) {
        this.setAttribute(name, '');
        return true;
      }
      return present;
    }
    getAttributeNames() {
      const out = [];
      const order = this.#order;
      for (let i = 0; i < order.length; i++) {
        if (N(ATTRIBUTE, handleOf(this), order[i][0]) !== null) out.push(order[i][1]);
      }
      return out;
    }
    get attributes() {
      const names = this.getAttributeNames();
      const out = [];
      for (let i = 0; i < names.length; i++) {
        out.push({
          name: names[i], localName: names[i], value: this.getAttribute(names[i]),
          namespaceURI: null, prefix: null, specified: true, ownerElement: this,
        });
      }
      out.item = itemOf;
      out.getNamedItem = (name) => {
        const key = lower(String(name));
        for (let i = 0; i < out.length; i++) if (lower(out[i].name) === key) return out[i];
        return null;
      };
      return out;
    }
    get textContent() {
      let text = '';
      const walk = (node) => {
        for (let child = node.firstChild; child !== null; child = child.nextSibling) {
          if (child instanceof Text) text += child.data;
          else walk(child);
        }
      };
      walk(this);
      return text;
    }
    set textContent(value) {
      removeChildren(this);
      const text = value === null || value === undefined ? '' : String(value);
      if (text.length > 0) this.appendChild(documentObject.createTextNode(text));
    }
    get children() {
      const out = [];
      for (let child = this.firstElementChild; child !== null; child = child.nextElementSibling) out.push(child);
      out.item = itemOf;
      return out;
    }
    get childElementCount() {
      return this.children.length;
    }
    get firstElementChild() {
      let child = this.firstChild;
      while (child !== null && !(child instanceof Element)) child = child.nextSibling;
      return child;
    }
    get lastElementChild() {
      let child = this.lastChild;
      while (child !== null && !(child instanceof Element)) child = child.previousSibling;
      return child;
    }
    get nextElementSibling() {
      let node = this.nextSibling;
      while (node !== null && !(node instanceof Element)) node = node.nextSibling;
      return node;
    }
    get previousElementSibling() {
      let node = this.previousSibling;
      while (node !== null && !(node instanceof Element)) node = node.previousSibling;
      return node;
    }
    append(...nodes) {
      for (let i = 0; i < nodes.length; i++) this.appendChild(toNode(nodes[i]));
    }
    prepend(...nodes) {
      const first = this.firstChild;
      for (let i = 0; i < nodes.length; i++) this.insertBefore(toNode(nodes[i]), first);
    }
    remove() {
      const parent = this.parentNode;
      if (parent !== null && parent !== documentObject) parent.removeChild(this);
    }
    get innerHTML() {
      let out = '';
      for (let child = this.firstChild; child !== null; child = child.nextSibling) out += serialize(child);
      return out;
    }
    set innerHTML(value) {
      removeChildren(this);
      parseFragment(this, value === null ? '' : String(value));
    }
    get outerHTML() {
      return serialize(this);
    }
    getElementsByTagName(name) {
      return collect(this, (node) => name === '*' || node.localName === lower(String(name)));
    }
    getElementsByClassName(names) {
      const wanted = splitSpaces(String(names));
      return collect(this, (node) => {
        const has = node.classList;
        for (let i = 0; i < wanted.length; i++) if (!has.contains(wanted[i])) return false;
        return wanted.length > 0;
      });
    }
    querySelector(selector) {
      const list = parseSelector(selector);
      const all = collect(this, (node) => matchesList(node, list));
      return all.length > 0 ? all[0] : null;
    }
    querySelectorAll(selector) {
      const list = parseSelector(selector);
      return collect(this, (node) => matchesList(node, list));
    }
    matches(selector) {
      return matchesList(this, parseSelector(selector));
    }
    closest(selector) {
      const list = parseSelector(selector);
      for (let node = this; node instanceof Element; node = node.parentNode) {
        if (matchesList(node, list)) return node;
      }
      return null;
    }
  }

  function toNode(value) {
    return value instanceof Node ? value : documentObject.createTextNode(String(value));
  }

  function removeChildren(parent) {
    let child = parent.firstChild;
    while (child !== null) {
      const next = child.nextSibling;
      parent.removeChild(child);
      child = next;
    }
  }

  function collect(root, test) {
    const out = [];
    const walk = (node) => {
      for (let child = node.firstElementChild; child !== null; child = child.nextElementSibling) {
        if (test(child)) out.push(child);
        walk(child);
      }
    };
    walk(root);
    out.item = itemOf;
    return out;
  }

  // The event handler IDL attributes (`onclick` and the rest). Their presence is what a library
  // tests with `'onclick' in element` to learn an event's casing, so they matter beyond their use.
  const HANDLERS = [
    'abort', 'animationend', 'animationiteration', 'animationstart', 'auxclick', 'beforeinput',
    'blur', 'cancel', 'change', 'click', 'close', 'contextmenu', 'copy', 'cut', 'dblclick', 'drag',
    'dragend', 'dragenter', 'dragleave', 'dragover', 'dragstart', 'drop', 'error', 'focus',
    'focusin', 'focusout', 'input', 'invalid', 'keydown', 'keypress', 'keyup', 'load', 'mousedown',
    'mouseenter', 'mouseleave', 'mousemove', 'mouseout', 'mouseover', 'mouseup', 'paste',
    'pointercancel', 'pointerdown', 'pointerenter', 'pointerleave', 'pointermove', 'pointerout',
    'pointerover', 'pointerup', 'reset', 'resize', 'scroll', 'select', 'submit', 'toggle',
    'touchcancel', 'touchend', 'touchmove', 'touchstart', 'transitionend', 'wheel',
  ];
  const handlerRecords = new Map();

  function defineHandlers(prototype) {
    for (let i = 0; i < HANDLERS.length; i++) {
      const type = HANDLERS[i];
      Object.defineProperty(prototype, 'on' + type, {
        get() {
          const records = handlerRecords.get(this);
          const record = records && records[type];
          return record ? record.value : null;
        },
        set(value) {
          if (typeof value !== 'function' && (value === null || typeof value !== 'object')) value = null;
          let records = handlerRecords.get(this);
          if (!records) handlerRecords.set(this, (records = {}));
          let record = records[type];
          if (!record) records[type] = record = { value: null, listener: null };
          record.value = value;
          if (value !== null && record.listener === null) {
            record.listener = function (event) {
              const handler = record.value;
              if (typeof handler !== 'function') return;
              if (handler.call(this, event) === false) event.preventDefault();
            };
            this.addEventListener(type, record.listener);
          } else if (value === null && record.listener !== null) {
            this.removeEventListener(type, record.listener);
            record.listener = null;
          }
        },
        enumerable: true,
        configurable: true,
      });
    }
  }

  function reflect(prototype, property, attribute) {
    Object.defineProperty(prototype, property, {
      get() {
        const value = this.getAttribute(attribute);
        return value === null ? '' : value;
      },
      set(value) {
        this.setAttribute(attribute, value);
      },
      enumerable: true,
      configurable: true,
    });
  }

  function reflectBoolean(prototype, property, attribute) {
    Object.defineProperty(prototype, property, {
      get() {
        return this.hasAttribute(attribute);
      },
      set(value) {
        if (value) this.setAttribute(attribute, '');
        else this.removeAttribute(attribute);
      },
      enumerable: true,
      configurable: true,
    });
  }

  class HTMLElement extends Element {
    click() {
      this.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true, composed: true }));
    }
    focus() {}
    blur() {}
  }
  defineHandlers(HTMLElement.prototype);
  reflect(HTMLElement.prototype, 'title', 'title');
  reflect(HTMLElement.prototype, 'lang', 'lang');
  reflect(HTMLElement.prototype, 'dir', 'dir');
  reflectBoolean(HTMLElement.prototype, 'hidden', 'hidden');

  // A form control's value and checkedness are its own state, not its attribute: setting `value`
  // leaves the `value` attribute (the default) alone, as a browser does, so the markup does not
  // show it.
  const controlState = new Map();
  function state(element) {
    let record = controlState.get(element);
    if (!record) controlState.set(element, (record = { value: null, checked: null }));
    return record;
  }

  class HTMLInputElement extends HTMLElement {
    get value() {
      const record = state(this);
      if (record.value !== null) return record.value;
      const value = this.getAttribute('value');
      return value === null ? '' : value;
    }
    set value(value) {
      state(this).value = value === null ? '' : String(value);
    }
    get checked() {
      const record = state(this);
      return record.checked !== null ? record.checked : this.hasAttribute('checked');
    }
    set checked(value) {
      state(this).checked = !!value;
    }
    get type() {
      const value = this.getAttribute('type');
      return value === null ? 'text' : lower(value);
    }
    set type(value) {
      this.setAttribute('type', value);
    }
  }
  reflect(HTMLInputElement.prototype, 'defaultValue', 'value');
  reflectBoolean(HTMLInputElement.prototype, 'defaultChecked', 'checked');
  reflect(HTMLInputElement.prototype, 'name', 'name');
  reflect(HTMLInputElement.prototype, 'placeholder', 'placeholder');
  reflectBoolean(HTMLInputElement.prototype, 'disabled', 'disabled');
  reflectBoolean(HTMLInputElement.prototype, 'readOnly', 'readonly');
  reflectBoolean(HTMLInputElement.prototype, 'required', 'required');

  class HTMLTextAreaElement extends HTMLElement {
    get value() {
      const record = state(this);
      return record.value !== null ? record.value : this.textContent;
    }
    set value(value) {
      state(this).value = value === null ? '' : String(value);
    }
    get defaultValue() {
      return this.textContent;
    }
    set defaultValue(value) {
      this.textContent = value;
    }
  }
  reflect(HTMLTextAreaElement.prototype, 'name', 'name');
  reflect(HTMLTextAreaElement.prototype, 'placeholder', 'placeholder');
  reflectBoolean(HTMLTextAreaElement.prototype, 'disabled', 'disabled');

  class HTMLButtonElement extends HTMLElement {
    get type() {
      const value = this.getAttribute('type');
      return value === null ? 'submit' : lower(value);
    }
    set type(value) {
      this.setAttribute('type', value);
    }
  }
  reflect(HTMLButtonElement.prototype, 'name', 'name');
  reflect(HTMLButtonElement.prototype, 'value', 'value');
  reflectBoolean(HTMLButtonElement.prototype, 'disabled', 'disabled');

  class HTMLOptionElement extends HTMLElement {
    get value() {
      const value = this.getAttribute('value');
      return value === null ? this.textContent : value;
    }
    set value(value) {
      this.setAttribute('value', value);
    }
    get selected() {
      const record = state(this);
      return record.checked !== null ? record.checked : this.hasAttribute('selected');
    }
    set selected(value) {
      state(this).checked = !!value;
    }
  }
  reflectBoolean(HTMLOptionElement.prototype, 'disabled', 'disabled');

  class HTMLSelectElement extends HTMLElement {
    get options() {
      return this.getElementsByTagName('option');
    }
    get value() {
      const options = this.options;
      for (let i = 0; i < options.length; i++) if (options[i].selected) return options[i].value;
      return options.length > 0 ? options[0].value : '';
    }
    set value(value) {
      const options = this.options;
      value = String(value);
      for (let i = 0; i < options.length; i++) options[i].selected = options[i].value === value;
    }
  }
  reflect(HTMLSelectElement.prototype, 'name', 'name');
  reflectBoolean(HTMLSelectElement.prototype, 'disabled', 'disabled');

  class HTMLLabelElement extends HTMLElement {}
  reflect(HTMLLabelElement.prototype, 'htmlFor', 'for');

  class SVGElement extends Element {}
  defineHandlers(SVGElement.prototype);

  const HTML_CLASSES = new Map([
    ['input', HTMLInputElement], ['textarea', HTMLTextAreaElement], ['button', HTMLButtonElement],
    ['option', HTMLOptionElement], ['select', HTMLSelectElement], ['label', HTMLLabelElement],
  ]);

  // The wrapper for a node created here, by its namespace and local name.
  function make(h, ns, local, prefix) {
    if (ns === XHTML) {
      const Class = HTML_CLASSES.get(local) || HTMLElement;
      return new Class(KEY, h, ns, local, prefix);
    }
    if (ns === SVG) return new SVGElement(KEY, h, ns, local, prefix);
    return new Element(KEY, h, ns, local, prefix);
  }

  // The one wrapper for a handle: made the first time the program reaches a node the runtime
  // created (the document's own elements), found every time after.
  function wrap(h) {
    const known = wrappers.get(h);
    if (known !== undefined) return known;
    const kind = N(KIND, h);
    if (kind === 3) return new Text(KEY, h);
    if (kind === 1) return make(h, XHTML, N(TAG, h));
    return null;
  }

  // ---- DOMTokenList -------------------------------------------------------------------------

  class DOMTokenList {
    #owner;
    #attribute;
    constructor(key, owner, attribute) {
      if (key !== KEY) illegal();
      this.#owner = owner;
      this.#attribute = attribute;
    }
    #tokens() {
      const value = this.#owner.getAttribute(this.#attribute);
      const tokens = value === null ? [] : splitSpaces(value);
      const out = [];
      for (let i = 0; i < tokens.length; i++) if (out.indexOf(tokens[i]) < 0) out.push(tokens[i]);
      return out;
    }
    #update(tokens) {
      if (tokens.length === 0 && this.#owner.getAttribute(this.#attribute) === null) return;
      this.#owner.setAttribute(this.#attribute, tokens.join(' '));
    }
    get length() {
      return this.#tokens().length;
    }
    get value() {
      const value = this.#owner.getAttribute(this.#attribute);
      return value === null ? '' : value;
    }
    set value(value) {
      this.#owner.setAttribute(this.#attribute, value);
    }
    item(index) {
      const token = this.#tokens()[index];
      return token === undefined ? null : token;
    }
    contains(token) {
      return this.#tokens().indexOf(String(token)) >= 0;
    }
    add(...tokens) {
      const list = this.#tokens();
      for (let i = 0; i < tokens.length; i++) {
        const token = validToken(tokens[i]);
        if (list.indexOf(token) < 0) list.push(token);
      }
      this.#update(list);
    }
    remove(...tokens) {
      const list = this.#tokens();
      for (let i = 0; i < tokens.length; i++) {
        const at = list.indexOf(validToken(tokens[i]));
        if (at >= 0) list.splice(at, 1);
      }
      this.#update(list);
    }
    toggle(token, force) {
      token = validToken(token);
      const list = this.#tokens();
      const at = list.indexOf(token);
      if (at >= 0) {
        if (force === true) return true;
        list.splice(at, 1);
        this.#update(list);
        return false;
      }
      if (force === false) return false;
      list.push(token);
      this.#update(list);
      return true;
    }
    replace(token, replacement) {
      token = validToken(token);
      replacement = validToken(replacement);
      const list = this.#tokens();
      const at = list.indexOf(token);
      if (at < 0) return false;
      const existing = list.indexOf(replacement);
      if (existing >= 0 && existing !== at) list.splice(at, 1);
      else list[at] = replacement;
      this.#update(list);
      return true;
    }
    forEach(callback, thisArg) {
      const list = this.#tokens();
      for (let i = 0; i < list.length; i++) callback.call(thisArg, list[i], i, this);
    }
    toString() {
      return this.value;
    }
    [Symbol.iterator]() {
      return this.#tokens()[Symbol.iterator]();
    }
  }

  function validToken(token) {
    token = String(token);
    if (token.length === 0) fail('SyntaxError', 'The token provided must not be empty.');
    for (let i = 0; i < token.length; i++) {
      if (isSpace(token.charCodeAt(i))) {
        fail('InvalidCharacterError', "The token provided ('" + token + "') contains HTML space characters.");
      }
    }
    return token;
  }

  // ---- CSSOM: element.style -----------------------------------------------------------------

  // The declarations of a style attribute, in order, as [name, value, important]. Splits on `;`
  // and `:` outside parentheses and quotes.
  function parseDeclarations(text) {
    const out = [];
    let depth = 0, quote = 0, start = 0;
    const pieces = [];
    for (let i = 0; i <= text.length; i++) {
      const code = i < text.length ? text.charCodeAt(i) : 59;
      if (quote !== 0) {
        if (code === quote) quote = 0;
      } else if (code === 34 || code === 39) {
        quote = code;
      } else if (code === 40) {
        depth++;
      } else if (code === 41) {
        if (depth > 0) depth--;
      } else if (code === 59 && depth === 0) {
        pieces.push(text.slice(start, i));
        start = i + 1;
      }
    }
    for (let i = 0; i < pieces.length; i++) {
      const piece = pieces[i];
      const colon = piece.indexOf(':');
      if (colon < 0) continue;
      let name = piece.slice(0, colon).trim();
      let value = piece.slice(colon + 1).trim();
      if (name.length === 0) continue;
      if (!name.startsWith('--')) name = lower(name);
      let important = false;
      const bang = value.lastIndexOf('!');
      if (bang >= 0 && lower(value.slice(bang + 1).trim()) === 'important') {
        important = true;
        value = value.slice(0, bang).trim();
      }
      if (value.length === 0) continue;
      setDeclaration(out, name, value, important);
    }
    return out;
  }

  function setDeclaration(list, name, value, important) {
    for (let i = 0; i < list.length; i++) {
      if (list[i][0] === name) {
        list[i] = [name, value, important];
        return;
      }
    }
    list.push([name, value, important]);
  }

  function serializeDeclarations(list) {
    let out = '';
    for (let i = 0; i < list.length; i++) {
      if (i > 0) out += ' ';
      out += list[i][0] + ': ' + list[i][1] + (list[i][2] ? ' !important' : '') + ';';
    }
    return out;
  }

  function propertyName(name) {
    name = String(name);
    return name.startsWith('--') ? name : lower(name);
  }

  class CSSStyleDeclaration {
    #owner;
    constructor(key, owner) {
      if (key !== KEY) illegal();
      this.#owner = owner;
    }
    #read() {
      const text = this.#owner.getAttribute('style');
      return text === null ? [] : parseDeclarations(text);
    }
    #write(list) {
      this.#owner.setAttribute('style', serializeDeclarations(list));
    }
    get cssText() {
      return serializeDeclarations(this.#read());
    }
    set cssText(value) {
      this.#write(parseDeclarations(value === null ? '' : String(value)));
    }
    get length() {
      return this.#read().length;
    }
    item(index) {
      const declaration = this.#read()[index];
      return declaration === undefined ? '' : declaration[0];
    }
    getPropertyValue(name) {
      name = propertyName(name);
      const list = this.#read();
      for (let i = 0; i < list.length; i++) if (list[i][0] === name) return list[i][1];
      return '';
    }
    getPropertyPriority(name) {
      name = propertyName(name);
      const list = this.#read();
      for (let i = 0; i < list.length; i++) if (list[i][0] === name) return list[i][2] ? 'important' : '';
      return '';
    }
    setProperty(name, value, priority) {
      name = propertyName(name);
      value = value === null || value === undefined ? '' : String(value).trim();
      if (value.length === 0) {
        this.removeProperty(name);
        return;
      }
      priority = priority === undefined || priority === null ? '' : lower(String(priority));
      if (priority !== '' && priority !== 'important') return;
      const list = this.#read();
      setDeclaration(list, name, value, priority === 'important');
      this.#write(list);
    }
    removeProperty(name) {
      name = propertyName(name);
      const list = this.#read();
      for (let i = 0; i < list.length; i++) {
        if (list[i][0] === name) {
          const old = list[i][1];
          list.splice(i, 1);
          this.#write(list);
          return old;
        }
      }
      return '';
    }
    get cssFloat() {
      return this.getPropertyValue('float');
    }
    set cssFloat(value) {
      this.setProperty('float', value);
    }
  }

  // The properties a CSSStyleDeclaration answers by name: `style.backgroundColor` and
  // `style['background-color']` both. A browser defines one per property it supports.
  const CSS_PROPERTIES = (
    'align-content align-items align-self all animation animation-delay animation-direction ' +
    'animation-duration animation-fill-mode animation-iteration-count animation-name ' +
    'animation-play-state animation-timing-function aspect-ratio backdrop-filter ' +
    'backface-visibility background background-attachment background-blend-mode background-clip ' +
    'background-color background-image background-origin background-position background-repeat ' +
    'background-size block-size border border-block border-bottom border-bottom-color ' +
    'border-bottom-left-radius border-bottom-right-radius border-bottom-style border-bottom-width ' +
    'border-collapse border-color border-image border-inline border-left border-left-color ' +
    'border-left-style border-left-width border-radius border-right border-right-color ' +
    'border-right-style border-right-width border-spacing border-style border-top border-top-color ' +
    'border-top-left-radius border-top-right-radius border-top-style border-top-width border-width ' +
    'bottom box-shadow box-sizing break-after break-before break-inside caption-side caret-color ' +
    'clear clip clip-path color column-count column-gap column-rule column-span column-width ' +
    'columns contain content counter-increment counter-reset cursor direction display empty-cells ' +
    'fill filter flex flex-basis flex-direction flex-flow flex-grow flex-shrink flex-wrap float ' +
    'font font-family font-feature-settings font-kerning font-size font-stretch font-style ' +
    'font-variant font-variant-numeric font-weight gap grid grid-area grid-auto-columns ' +
    'grid-auto-flow grid-auto-rows grid-column grid-column-end grid-column-gap grid-column-start ' +
    'grid-gap grid-row grid-row-end grid-row-gap grid-row-start grid-template ' +
    'grid-template-areas grid-template-columns grid-template-rows height hyphens image-rendering ' +
    'inline-size inset isolation justify-content justify-items justify-self left letter-spacing ' +
    'line-break line-height list-style list-style-image list-style-position list-style-type margin ' +
    'margin-block margin-bottom margin-inline margin-left margin-right margin-top mask max-block-size ' +
    'max-height max-inline-size max-width min-block-size min-height min-inline-size min-width ' +
    'mix-blend-mode object-fit object-position opacity order orphans outline outline-color ' +
    'outline-offset outline-style outline-width overflow overflow-wrap overflow-x overflow-y ' +
    'overscroll-behavior padding padding-block padding-bottom padding-inline padding-left ' +
    'padding-right padding-top page-break-after page-break-before page-break-inside perspective ' +
    'perspective-origin place-content place-items place-self pointer-events position quotes ' +
    'resize right rotate row-gap scale scroll-behavior scroll-margin scroll-padding ' +
    'scroll-snap-align scroll-snap-type shape-outside stroke stroke-width tab-size table-layout ' +
    'text-align text-align-last text-decoration text-decoration-color text-decoration-line ' +
    'text-decoration-style text-indent text-overflow text-shadow text-transform text-underline-offset ' +
    'top touch-action transform transform-origin transform-style transition transition-delay ' +
    'transition-duration transition-property transition-timing-function translate unicode-bidi ' +
    'user-select vertical-align visibility white-space widows width will-change word-break ' +
    'word-spacing word-wrap writing-mode z-index zoom'
  ).split(' ');

  function camelCase(name) {
    let out = '';
    for (let i = 0; i < name.length; i++) {
      if (name[i] === '-' && i + 1 < name.length) {
        out += name[i + 1].toUpperCase();
        i++;
      } else {
        out += name[i];
      }
    }
    return out;
  }

  for (let i = 0; i < CSS_PROPERTIES.length; i++) {
    const name = CSS_PROPERTIES[i];
    const descriptor = {
      get() {
        return this.getPropertyValue(name);
      },
      set(value) {
        this.setProperty(name, value);
      },
      enumerable: true,
      configurable: true,
    };
    Object.defineProperty(CSSStyleDeclaration.prototype, camelCase(name), descriptor);
    if (name.indexOf('-') >= 0) Object.defineProperty(CSSStyleDeclaration.prototype, name, descriptor);
  }

  // ---- markup: serialization and a small fragment parser ------------------------------------

  const VOID = new Set(['area', 'base', 'br', 'col', 'embed', 'hr', 'img', 'input', 'link', 'meta',
    'param', 'source', 'track', 'wbr']);
  const RAW_TEXT = new Set(['style', 'script', 'xmp', 'iframe', 'noembed', 'noframes', 'plaintext']);
  // RCDATA: text up to the appropriate end tag like raw text, but character references decode.
  const RCDATA = new Set(['textarea', 'title']);

  function escapeText(text) {
    return text.replaceAll('&', '&amp;').replaceAll('\u00a0', '&nbsp;').replaceAll('<', '&lt;')
      .replaceAll('>', '&gt;');
  }

  function escapeAttribute(text) {
    return text.replaceAll('&', '&amp;').replaceAll('\u00a0', '&nbsp;').replaceAll('"', '&quot;');
  }

  // HTML's fragment serialization algorithm, for the node kinds this document has.
  function serialize(node) {
    if (node instanceof Text) {
      const parent = node.parentNode;
      if (parent instanceof Element && parent.namespaceURI === XHTML && RAW_TEXT.has(parent.localName)) {
        return node.data;
      }
      return escapeText(node.data);
    }
    const name = node.namespaceURI === XHTML ? node.localName : node.tagName;
    let out = '<' + name;
    const names = node.getAttributeNames();
    for (let i = 0; i < names.length; i++) {
      out += ' ' + names[i] + '="' + escapeAttribute(node.getAttribute(names[i])) + '"';
    }
    out += '>';
    if (node.namespaceURI === XHTML && VOID.has(node.localName)) return out;
    for (let child = node.firstChild; child !== null; child = child.nextSibling) out += serialize(child);
    return out + '</' + name + '>';
  }

  const ENTITIES = new Map([['amp', '&'], ['lt', '<'], ['gt', '>'], ['quot', '"'], ['apos', "'"],
    ['nbsp', '\u00a0']]);

  function decodeEntities(text) {
    if (text.indexOf('&') < 0) return text;
    let out = '';
    for (let i = 0; i < text.length; i++) {
      if (text[i] !== '&') {
        out += text[i];
        continue;
      }
      const end = text.indexOf(';', i);
      if (end < 0 || end - i > 10) {
        out += '&';
        continue;
      }
      const name = text.slice(i + 1, end);
      let decoded;
      if (name[0] === '#') {
        const code = name[1] === 'x' || name[1] === 'X' ? parseInt(name.slice(2), 16) : parseInt(name.slice(1), 10);
        if (code === code && code > 0 && code <= 0x10ffff) decoded = String.fromCodePoint(code);
      } else {
        decoded = ENTITIES.get(name);
      }
      if (decoded === undefined) {
        out += '&';
      } else {
        out += decoded;
        i = end;
      }
    }
    return out;
  }

  // `innerHTML = …` for well-formed markup: elements, attributes, text, character references,
  // void and self-closing elements, comments dropped (the tree has none). Not HTML's tree builder:
  // no implied tags and no error recovery beyond closing what is open.
  function parseFragment(context, html) {
    const stack = [context];
    let i = 0;
    const top = () => stack[stack.length - 1];
    const text = (from, to) => {
      if (to > from) top().appendChild(documentObject.createTextNode(decodeEntities(html.slice(from, to))));
    };
    while (i < html.length) {
      const open = html.indexOf('<', i);
      if (open < 0) {
        text(i, html.length);
        break;
      }
      text(i, open);
      if (html.startsWith('<!--', open)) {
        const close = html.indexOf('-->', open + 4);
        i = close < 0 ? html.length : close + 3;
        continue;
      }
      if (html[open + 1] === '!' || html[open + 1] === '?') {
        const close = html.indexOf('>', open);
        i = close < 0 ? html.length : close + 1;
        continue;
      }
      if (html[open + 1] === '/') {
        const close = html.indexOf('>', open);
        const name = lower(html.slice(open + 2, close < 0 ? html.length : close).trim());
        for (let depth = stack.length - 1; depth > 0; depth--) {
          if (stack[depth].localName === name) {
            stack.length = depth;
            break;
          }
        }
        i = close < 0 ? html.length : close + 1;
        continue;
      }
      let j = open + 1;
      while (j < html.length && !isSpace(html.charCodeAt(j)) && html[j] !== '>' && html[j] !== '/') j++;
      const tag = html.slice(open + 1, j);
      // HTML opens a tag only where an ASCII letter follows `<`; anything else is text, as is a
      // name createElement would refuse.
      if (tag.length === 0 || !isAsciiAlpha(tag.charCodeAt(0)) || !isValidElementName(tag)) {
        text(open, open + 1);
        i = open + 1;
        continue;
      }
      const parent = top();
      const inSvg = tag === 'svg' || (parent instanceof Element && parent.namespaceURI === SVG && parent.localName !== 'foreignObject');
      const element = inSvg
        ? documentObject.createElementNS(SVG, tag)
        : documentObject.createElement(tag);
      let selfClosing = false;
      while (j < html.length) {
        while (j < html.length && isSpace(html.charCodeAt(j))) j++;
        if (html[j] === '>') {
          j++;
          break;
        }
        if (html[j] === '/') {
          selfClosing = true;
          j++;
          continue;
        }
        const nameStart = j;
        while (j < html.length && !isSpace(html.charCodeAt(j)) && html[j] !== '=' && html[j] !== '>' && html[j] !== '/') j++;
        const name = html.slice(nameStart, j);
        let value = '';
        while (j < html.length && isSpace(html.charCodeAt(j))) j++;
        if (html[j] === '=') {
          j++;
          while (j < html.length && isSpace(html.charCodeAt(j))) j++;
          const quote = html[j];
          if (quote === '"' || quote === "'") {
            const close = html.indexOf(quote, j + 1);
            value = html.slice(j + 1, close < 0 ? html.length : close);
            j = close < 0 ? html.length : close + 1;
          } else {
            const valueStart = j;
            while (j < html.length && !isSpace(html.charCodeAt(j)) && html[j] !== '>') j++;
            value = html.slice(valueStart, j);
          }
        }
        // An attribute whose name could not be set is dropped, not a parse failure midway.
        if (isValidAttributeName(name) && !element.hasAttribute(name)) {
          element.setAttribute(name, decodeEntities(value));
        }
      }
      parent.appendChild(element);
      i = j;
      const local = element.localName;
      const rcdata = element.namespaceURI === XHTML && RCDATA.has(local);
      if (element.namespaceURI === XHTML && (RAW_TEXT.has(local) || rcdata)) {
        // The end tag is `</name` followed by whitespace, `/` or `>` (HTML "appropriate end tag"),
        // found on an ASCII-lowercased copy, which keeps every offset of the original.
        const folded = lower(html);
        let close = folded.indexOf('</' + local, i);
        while (close >= 0) {
          const next = close + 2 + local.length;
          const code = next < html.length ? html.charCodeAt(next) : 62;
          if (isSpace(code) || code === 47 || code === 62) break;
          close = folded.indexOf('</' + local, close + 1);
        }
        const end = close < 0 ? html.length : close;
        if (end > i) {
          const content = html.slice(i, end);
          element.appendChild(documentObject.createTextNode(rcdata ? decodeEntities(content) : content));
        }
        const after = close < 0 ? html.length : html.indexOf('>', close);
        i = after < 0 ? html.length : after + 1;
        continue;
      }
      if (!selfClosing && !(element.namespaceURI === XHTML && VOID.has(local))) stack.push(element);
    }
  }

  // ---- selectors: compound selectors with descendant and child combinators ------------------

  function parseSelector(selector) {
    selector = String(selector);
    const out = [];
    const groups = selector.split(',');
    for (let g = 0; g < groups.length; g++) {
      const source = groups[g].trim();
      if (source.length === 0) fail('SyntaxError', "'" + selector + "' is not a valid selector.");
      const parts = [];
      let combinator = ' ';
      let i = 0;
      while (i < source.length) {
        while (i < source.length && isSpace(source.charCodeAt(i))) i++;
        if (source[i] === '>') {
          combinator = '>';
          i++;
          continue;
        }
        const compound = { tag: null, id: null, classes: [], attributes: [], combinator };
        combinator = ' ';
        const start = i;
        while (i < source.length && !isSpace(source.charCodeAt(i)) && source[i] !== '>') {
          const c = source[i];
          if (c === '#' || c === '.') {
            let j = i + 1;
            while (j < source.length && '#.[> \t\n'.indexOf(source[j]) < 0) j++;
            const name = source.slice(i + 1, j);
            if (c === '#') compound.id = name;
            else compound.classes.push(name);
            i = j;
          } else if (c === '[') {
            const close = source.indexOf(']', i);
            if (close < 0) fail('SyntaxError', "'" + selector + "' is not a valid selector.");
            const body = source.slice(i + 1, close);
            const eq = body.indexOf('=');
            if (eq < 0) {
              compound.attributes.push([body.trim(), null]);
            } else {
              let value = body.slice(eq + 1).trim();
              if (value[0] === '"' || value[0] === "'") value = value.slice(1, value.length - 1);
              compound.attributes.push([body.slice(0, eq).trim(), value]);
            }
            i = close + 1;
          } else if (c === ':') {
            fail('SyntaxError', "'" + selector + "': pseudo-classes are not supported.");
          } else {
            let j = i;
            while (j < source.length && '#.[> \t\n'.indexOf(source[j]) < 0) j++;
            compound.tag = lower(source.slice(i, j));
            i = j;
          }
        }
        if (i === start) break;
        parts.push(compound);
      }
      out.push(parts);
    }
    return out;
  }

  function matchesCompound(element, compound) {
    if (compound.tag !== null && compound.tag !== '*' && element.localName !== compound.tag) return false;
    if (compound.id !== null && element.id !== compound.id) return false;
    for (let i = 0; i < compound.classes.length; i++) {
      if (!element.classList.contains(compound.classes[i])) return false;
    }
    for (let i = 0; i < compound.attributes.length; i++) {
      const value = element.getAttribute(compound.attributes[i][0]);
      if (value === null) return false;
      if (compound.attributes[i][1] !== null && value !== compound.attributes[i][1]) return false;
    }
    return true;
  }

  function matchesFrom(element, parts, index) {
    if (!matchesCompound(element, parts[index])) return false;
    if (index === 0) return true;
    const combinator = parts[index].combinator;
    for (let node = element.parentNode; node instanceof Element; node = node.parentNode) {
      if (matchesFrom(node, parts, index - 1)) return true;
      if (combinator === '>') return false;
    }
    return false;
  }

  function matchesList(element, list) {
    for (let i = 0; i < list.length; i++) {
      if (list[i].length > 0 && matchesFrom(element, list[i], list[i].length - 1)) return true;
    }
    return false;
  }

  // ---- the document -------------------------------------------------------------------------

  class Document extends Node {
    constructor(key) {
      if (key !== KEY) illegal();
      super(KEY, 0);
    }
    get nodeType() { return 9; }
    get nodeName() { return '#document'; }
    get documentElement() { return wrap(ROOT); }
    get head() {
      return this.documentElement.getElementsByTagName('head')[0] || null;
    }
    get body() {
      const html = this.documentElement;
      for (let child = html.firstElementChild; child !== null; child = child.nextElementSibling) {
        if (child.localName === 'body') return child;
      }
      return null;
    }
    get childNodes() {
      const out = [wrap(ROOT)];
      out.item = itemOf;
      return out;
    }
    get children() {
      return this.childNodes;
    }
    get readyState() { return 'complete'; }
    get contentType() { return 'text/html'; }
    get compatMode() { return 'CSS1Compat'; }
    get characterSet() { return 'UTF-8'; }
    get activeElement() { return this.body; }
    get defaultView() { return null; }
    get title() {
      const title = this.documentElement.getElementsByTagName('title')[0];
      return title ? title.textContent : '';
    }
    createElement(name) {
      name = String(name);
      if (!isValidElementName(name)) {
        fail('InvalidCharacterError', "The tag name provided ('" + name + "') is not a valid name.");
      }
      const local = lower(name);
      return make(N(CREATE_ELEMENT, local), XHTML, local, null);
    }
    createElementNS(namespace, qualifiedName) {
      const ns = namespace === null || namespace === undefined || namespace === '' ? null : String(namespace);
      const name = String(qualifiedName);
      const colon = name.indexOf(':');
      const prefix = colon < 0 ? null : name.slice(0, colon);
      const local = colon < 0 ? name : name.slice(colon + 1);
      if (!isValidElementName(local) || (prefix !== null && !isValidAttributeName(prefix))) {
        fail('InvalidCharacterError', "The qualified name provided ('" + name + "') is not a valid name.");
      }
      return make(N(CREATE_ELEMENT, local), ns, local, prefix);
    }
    createTextNode(data) {
      return new Text(KEY, N(CREATE_TEXT, String(data)));
    }
    createEvent(kind) {
      const event = new Event('');
      event.initEvent('', false, false);
      return event;
    }
    getElementById(id) {
      id = String(id);
      const found = collect(this.documentElement, (node) => node.id === id);
      return this.documentElement.id === id ? this.documentElement : found.length > 0 ? found[0] : null;
    }
    getElementsByTagName(name) {
      const root = this.documentElement;
      const found = root.getElementsByTagName(name);
      if (name === '*' || root.localName === lower(String(name))) found.unshift(root);
      return found;
    }
    getElementsByClassName(names) {
      return this.documentElement.getElementsByClassName(names);
    }
    querySelector(selector) {
      const root = this.documentElement;
      return root.matches(selector) ? root : root.querySelector(selector);
    }
    querySelectorAll(selector) {
      const root = this.documentElement;
      const found = root.querySelectorAll(selector);
      if (root.matches(selector)) found.unshift(root);
      return found;
    }
    appendChild() {
      fail('HierarchyRequestError', 'Only one element on document allowed.');
    }
    insertBefore() {
      fail('HierarchyRequestError', 'Only one element on document allowed.');
    }
  }
  defineHandlers(Document.prototype);

  documentObject = new Document(KEY);

  // Events a host delivers (a click the window hit-tested to a node): trusted, bubbling and
  // cancelable, a MouseEvent for the pointer's types.
  const MOUSE_TYPES = new Set(['click', 'dblclick', 'mousedown', 'mouseup', 'mousemove', 'mouseover',
    'mouseout', 'mouseenter', 'mouseleave', 'contextmenu', 'auxclick']);
  N(SET_DISPATCHER, function (h, type) {
    const target = wrap(h);
    if (target === null) return true;
    const init = { bubbles: true, cancelable: true, composed: true };
    const event = MOUSE_TYPES.has(type) ? new MouseEvent(type, init) : new Event(type, init);
    return target.dispatchEvent(makeTrusted(event));
  });

  // The globals: interface objects are writable, not enumerable and configurable, as WebIDL
  // defines them; `document` is enumerable and read-only, as on a Window.
  const interfaces = {
    EventTarget, Node, CharacterData, Text, Element, HTMLElement, HTMLInputElement,
    HTMLTextAreaElement, HTMLButtonElement, HTMLOptionElement, HTMLSelectElement, HTMLLabelElement,
    SVGElement, Document, Event, CustomEvent, UIEvent, MouseEvent, PointerEvent, KeyboardEvent,
    FocusEvent, InputEvent, DOMException, DOMTokenList, CSSStyleDeclaration,
  };
  const names = Object.keys(interfaces);
  for (let i = 0; i < names.length; i++) {
    Object.defineProperty(globalThis, names[i], {
      value: interfaces[names[i]], writable: true, enumerable: false, configurable: true,
    });
  }
  Object.defineProperty(globalThis, 'document', {
    value: documentObject, writable: false, enumerable: true, configurable: true,
  });
})();
