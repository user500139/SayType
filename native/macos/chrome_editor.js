// Runs in Chrome's Apple Events isolated world. No page text leaves the tab.
(function captureSayTypeEditor(token) {
    const slot = Symbol.for("dev.saytype.chrome-editor");
    globalThis[slot]?.("", "release");
    if (!document.hasFocus()) return "page-unfocused";

    function activeEditor(doc) {
        let node = doc.activeElement;
        while (node) {
            const nested = node.shadowRoot?.activeElement ||
                (node.localName === "iframe" && node.contentDocument?.activeElement);
            if (!nested) break;
            node = nested;
        }
        return node;
    }

    const field = activeEditor(document);
    if (!field) return "unavailable";
    const doc = field.ownerDocument;
    const pageURL = location.href;
    const frameURL = doc.URL;
    const plain = field.localName === "textarea" ||
        (field.localName === "input" && ["text", "search", "tel", "url"].includes(field.type));
    if ((!plain && !field.isContentEditable) || field.disabled || field.readOnly) return "unavailable";

    const inputType = field.type;
    const original = plain ? field.value : field.innerHTML;
    const start = plain ? field.selectionStart : null;
    const end = plain ? field.selectionEnd : null;
    const selection = doc.getSelection();
    const range = !plain && selection?.rangeCount === 1 ? selection.getRangeAt(0).cloneRange() : null;
    if (plain ? start === null || end === null : !range || !field.contains(range.commonAncestorContainer))
        return "unavailable";

    // Count text, explicit line breaks and block boundaries alike, including in
    // detached clones. A single trailing <br> is a common empty-editor placeholder.
    function richText(node) {
        if (node.nodeType === Node.TEXT_NODE) return node.data;
        if (node.nodeName === "BR") return "\n";
        let result = "";
        for (const child of node.childNodes) {
            if (child.previousSibling && /^(DIV|P|LI|PRE|BLOCKQUOTE|H[1-6])$/.test(child.nodeName)) result += "\n";
            result += richText(child);
        }
        return result;
    }

    function pathFromField(node) {
        const path = [];
        while (node !== field) {
            const parent = node.parentNode;
            path.unshift(Array.prototype.indexOf.call(parent.childNodes, node));
            node = parent;
        }
        return path;
    }
    const startPath = range && pathFromField(range.startContainer);
    const endPath = range && pathFromField(range.endContainer);
    const startNode = range?.startContainer, endNode = range?.endContainer;
    const startOffset = range?.startOffset, endOffset = range?.endOffset;

    function insertAtRange(where, text) {
        const fragment = doc.createDocumentFragment();
        for (const [index, line] of text.split("\n").entries()) {
            if (index) fragment.append(doc.createElement("br"));
            if (line) fragment.append(doc.createTextNode(line));
        }
        where.deleteContents();
        const last = fragment.lastChild;
        where.insertNode(fragment);
        if (last) where.setStartAfter(last);
        where.collapse(true);
    }
    function expectedRichText(text) {
        const clone = field.cloneNode(true);
        const follow = path => path.reduce((node, i) => node.childNodes[i], clone);
        const copy = doc.createRange();
        copy.setStart(follow(startPath), startOffset);
        copy.setEnd(follow(endPath), endOffset);
        insertAtRange(copy, text);
        return richText(clone);
    }
    function sameTarget() {
        return location.href === pageURL && doc.defaultView?.document === doc && doc.URL === frameURL &&
            field.isConnected && (plain ? field.type === inputType && !field.disabled && !field.readOnly : field.isContentEditable);
    }
    function unchanged() {
        if (plain) return field.value === original;
        return field.innerHTML === original && field.contains(startNode) && field.contains(endNode) &&
            range.startContainer === startNode && range.endContainer === endNode &&
            range.startOffset === startOffset && range.endOffset === endOffset;
    }
    function inputEvent(type, text) {
        return new InputEvent(type, { bubbles: true, composed: true, cancelable: type === "beforeinput",
            inputType: "insertText", data: text });
    }
    function release() {
        if (globalThis[slot] === edit) delete globalThis[slot];
        window.removeEventListener("pagehide", release);
    }
    let attempted = false;
    let expected;
    let placeholder = false;
    function matches() {
        if (plain) return field.value === expected;
        const actual = richText(field);
        return actual === expected || (placeholder && expected.endsWith("\n") && actual === expected.slice(0, -1));
    }

    function edit(key, operation, text) {
        if (key !== token && !(operation === "release" && key === "")) return "stale";
        if (operation === "release") { release(); return "released"; }
        if (!sameTarget()) return "stale";
        if (operation === "focus") return document.hasFocus() && activeEditor(document) === field ? "focused" : "background";
        if (operation === "verify") return attempted && matches() ? "verified" : "unconfirmed";
        if (operation !== "insert" || attempted || !unchanged()) return "changed";
        attempted = true;
        text = text.replace(/\r\n?/g, "\n");
        if (plain && field.localName === "input" && text.includes("\n")) return "unsupported";
        expected = plain ? original.slice(0, start) + text + original.slice(end) : expectedRichText(text);
        placeholder = !plain && field.textContent === "" && field.querySelectorAll("br").length === 1;
        if (plain && field.maxLength >= 0 && expected.length > field.maxLength) return "unsupported";
        if (!field.dispatchEvent(inputEvent("beforeinput", text))) return "attempted";
        if (!sameTarget() || !unchanged()) return "unconfirmed";

        if (plain) {
            field.setRangeText(text, start, end, "end");
        } else {
            // Only use the browser editing command when its current selection is
            // ours. It integrates with rich editors' input/undo handling.
            const current = selection.rangeCount === 1 && selection.getRangeAt(0);
            if (activeEditor(document) === field && current && current.startContainer === startNode &&
                current.endContainer === endNode && current.startOffset === startOffset && current.endOffset === endOffset) {
                if (doc.execCommand("insertText", false, text)) return "attempted";
                if (!sameTarget() || !unchanged()) return "unconfirmed";
            }
            // A different field may now own the page selection. Mutate only the
            // original range and leave that other field and its selection alone.
            insertAtRange(range, text);
        }
        field.dispatchEvent(inputEvent("input", text));
        return "attempted";
    }
    globalThis[slot] = edit;
    window.addEventListener("pagehide", release, { once: true });
    return "captured";
})
