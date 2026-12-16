request => {
    'use strict';
    // Only the named isolated world can see the mapping. Never put handles on DOM nodes.
    const slot = Symbol.for('herdr.semantic.v1');
    const state = globalThis[slot] ??= {refs:new Map(), ids:new WeakMap()};
    const clip = (text, limit = 160) => String(text || '').slice(0, limit).toWellFormed();
    const excluded = 'script,style,noscript,template,[hidden],[aria-hidden="true" i]';
    const privateText = 'textarea,input,[contenteditable]:not([contenteditable="false" i])';
    const visible = node => !node.closest(excluded) && node.checkVisibility({
        opacityProperty:true, visibilityProperty:true, contentVisibilityAuto:true,
    }) && node.getClientRects().length > 0;

    // Cap both traversal and output (including single enormous text nodes). Do not
    // serialize page markup: attributes and editable descendants can hold secrets.
    function read(root, html = false, visit = null, limit = 16384) {
        let output = '', truncated = false, remaining = visit ? 12000 : 2000;
        const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT);
        function walk(depth) {
            const node = walker.currentNode;
            if (--remaining < 0 || depth > 80 || (!visit && output.length >= limit)) {
                truncated = true;
                return;
            }
            if (node instanceof Text) {
                if (output.length >= limit) { truncated = true; return; }
                const part = node.substringData(0, limit - output.length);
                if (part.length < node.length) truncated = true;
                output += html ? part.replaceAll('&', '&amp;').replaceAll('<', '&lt;') : part + ' ';
                return;
            }
            // Form named properties can shadow DOM methods. Traverse it only as a container.
            const form = node instanceof HTMLFormElement;
            const style = getComputedStyle(node);
            if (style.display === 'none' || style.visibility !== 'visible' || style.opacity === '0') return;
            if (!form && node.matches(excluded)) return;
            if (!form && visit && visible(node)) visit(node);
            let tag;
            if (html) {
                tag = form ? 'form' : clip(node.localName, 64).replace(/[^a-z0-9-]/gi, '');
                output += `<${tag}>`;
            }
            if ((form || !node.matches(privateText)) && walker.firstChild()) {
                do {
                    walk(depth + 1);
                } while (remaining > 0 && (visit || !truncated) && walker.nextSibling());
                walker.parentNode();
            }
            if (html) output += `</${tag}>`;
        }
        if (root instanceof HTMLFormElement || !root.parentElement?.closest(privateText)) walk(0);
        const text = html ? output : output.replace(/\s+/g, ' ').trim();
        return {text:clip(text, limit), truncated:truncated || remaining <= 0 || text.length > limit};
    }

    const roles = new Map(Object.entries({
        button:'button', textarea:'textbox', select:'combobox', summary:'button',
        h1:'heading', h2:'heading', h3:'heading', h4:'heading', h5:'heading', h6:'heading',
        img:'img', nav:'navigation', main:'main', dialog:'dialog', progress:'progressbar',
    }));
    function role(node) {
        const explicit = clip(node.getAttribute('role'), 48).trim().split(/\s/)[0];
        if (explicit) return explicit;
        if (node.matches('a[href],area[href]')) return 'link';
        if (node instanceof HTMLInputElement) {
            switch (node.type) {
                case 'checkbox': case 'radio': return node.type;
                case 'range': return 'slider';
                case 'number': return 'spinbutton';
                case 'search': return 'searchbox';
                case 'button': case 'submit': case 'reset': case 'image': case 'file': return 'button';
                default: return 'textbox';
            }
        }
        if (node.isContentEditable) return 'textbox';
        return roles.get(node.localName) || (node.tabIndex >= 0 ? 'generic' : '');
    }
    function name(node) {
        const ids = clip(node.getAttribute('aria-labelledby'), 256).trim();
        const labelText = label => label ? read(label, false, null, 160).text : '';
        const labelled = ids && ids.split(/\s+/).slice(0, 4)
            .map(id => labelText(document.getElementById(id))).join(' ').trim();
        return clip(labelled || node.getAttribute('aria-label') || labelText(node.labels?.[0]) ||
            node.getAttribute('alt') || node.getAttribute('placeholder') ||
            labelText(node) || node.getAttribute('title'));
    }
    const disabled = node => node.matches(':disabled') ||
        !!node.closest('[inert],[aria-disabled="true" i]');
    function describe(node, ref) {
        const item = {ref, role:role(node), name:name(node),
            tag:clip(node.localName, 64), disabled:disabled(node)};
        if (node.matches('input[type=checkbox],input[type=radio]')) item.checked = node.checked;
        if (node instanceof HTMLInputElement) item.type = node.type;
        if (node.hasAttribute('aria-expanded')) {
            item.expanded = node.getAttribute('aria-expanded') === 'true';
        }
        return item;
    }
    function bounds(node) {
        const {x,y,width,height} = node.getBoundingClientRect();
        return {x:x + scrollX, y:y + scrollY, width, height};
    }
    function mark(node, label) {
        if (!state.overlay) {
            const host = document.createElement('div');
            host.style.cssText = `all:initial!important;position:absolute!important;
                top:0!important;left:0!important;pointer-events:none!important;
                z-index:2147483647!important`;
            state.overlay = host.attachShadow({mode:'closed'});
            document.documentElement.append(host);
        }
        const box = document.createElement('div');
        const {x,y,width,height} = bounds(node);
        box.style.cssText = `position:absolute;left:${x}px;top:${y}px;
            width:${width}px;height:${height}px;outline:2px solid #e23;pointer-events:none`;
        if (!label) {
            const cursor = document.createElement('div');
            cursor.style.cssText = 'position:absolute;left:50%;top:50%;width:12px;height:12px;border-radius:50%;background:#e23;border:2px solid white';
            box.append(cursor);
        }
        if (label) {
            const badge = document.createElement('span');
            badge.style.cssText = 'background:#e23;color:white;font:bold 12px sans-serif';
            badge.textContent = String(label);
            box.append(badge);
        }
        state.overlay.append(box);
    }
    function snapshot() {
        const refs = new Map(), ids = new WeakMap(), files = new WeakSet(), elements = [];
        let overflow = false;
        const content = read(document.body || document.documentElement, false, node => {
            const kind = role(node);
            if (!kind || kind === 'none' || kind === 'presentation') return;
            if (elements.length >= 256) { overflow = true; return; }
            let ref = state.ids.get(node);
            if (!ref) {
                const bytes = crypto.getRandomValues(new Uint8Array(16));
                ref = Array.from(bytes, byte => byte.toString(16).padStart(2, '0')).join('');
            }
            ids.set(node, ref);
            refs.set(ref, new WeakRef(node));
            if (node.matches('input[type=file]')) files.add(node);
            const item = describe(node, ref);
            elements.push(item);
            if (request.annotate) item.annotation = elements.length;
        });
        state.refs = refs;
        state.ids = ids;
        state.files = files;
        if (request.annotate) for (const item of elements) mark(resolve(item.ref), item.annotation);
        return {url:clip(location.href, 4096), title:clip(document.title, 512), elements,
            text:content.text, truncated:overflow || content.truncated};
    }
    if (request.op === 'snapshot' || request.op === 'highlight') {
        state.overlay?.host.remove();
        state.overlay = null;
    }
    if (request.op === 'snapshot') return snapshot();
    function resolve(ref) {
        const node = state.refs.get(ref)?.deref();
        if (!node?.isConnected || node.getRootNode() !== document) return null;
        return node;
    }
    const node = resolve(request.ref);
    if (request.op === 'upload') {
        // callFunctionOn returns a handle even for an error object. Throw instead.
        if (!(node instanceof HTMLInputElement) || node.type !== 'file' || node.webkitdirectory ||
            disabled(node) || !visible(node) || !state.files.has(node)) throw Error('invalid file input');
        return node;
    }
    if (request.op === 'point') {
        if (request.wheel && !request.ref) return {x:innerWidth / 2, y:innerHeight / 2};
        // A mousedown handler may move or remove the button before mouseup.
        if (request.release && state.pointer?.ref === request.ref) {
            const {x,y} = state.pointer;
            state.pointer = null;
            return {x,y};
        }
        if (request.to && !resolve(request.to)) return {error:'stale drag destination'};
    }
    if (!node && request.op === 'visible' && state.refs.has(request.ref)) return {visible:false};
    if (!node) return {error:'stale element reference; take a new snapshot'};
    switch (request.op) {
        case 'visible': return {visible:visible(node)};
        case 'bounds': return bounds(node);
        case 'highlight': mark(node); return {ok:true};
        case 'inspect': return {
            ...describe(node, request.ref), visible:visible(node), bounds:bounds(node),
            overflowX:node.scrollWidth > node.clientWidth,
            overflowY:node.scrollHeight > node.clientHeight,
        };
        case 'text': return read(node);
        case 'html': {
            const {text, truncated} = read(node, true);
            return {html:text, truncated};
        }
        case 'styles': {
            const style = getComputedStyle(node);
            const keys = ['display','position','color','backgroundColor','fontSize',
                'fontWeight','fontFamily','visibility','opacity','overflowX','overflowY',
                'margin','padding','border','width','height','zIndex'];
            return Object.fromEntries(keys.map(key => [key, clip(style[key], 256)]));
        }
    }
    if (!visible(node) || disabled(node)) return {error:'element hidden or disabled'};
    if (request.op === 'point') {
        node.scrollIntoView({behavior:'instant', block:'nearest', inline:'nearest'});
        const rect = node.getBoundingClientRect();
        const x = (Math.max(rect.left, 0) + Math.min(innerWidth, rect.right)) / 2;
        const y = (Math.max(rect.top, 0) + Math.min(innerHeight, rect.bottom)) / 2;
        const hit = document.elementFromPoint(x,y);
        if (!node.contains(hit)) return {error:'element covered or off screen'};
        for (let child = hit; child !== node; child = child.parentElement) {
            if (child.matches('a[href],button,input,select,textarea,[tabindex],[role=button],[role=link],[contenteditable]')) {
                return {error:'target contains another control; use its own reference'};
            }
        }
        state.pointer = {ref:request.ref, x, y};
        return {x,y};
    }
    if (request.op === 'check') {
        if (!node.matches('input[type=checkbox],input[type=radio]')) {
            return {error:'not a checkbox or radio'};
        }
        if (node.checked !== request.checked) node.click();
        return node.checked === request.checked ? {checked:node.checked} : {error:'check failed'};
    }
    if (request.op === 'select') {
        if (!(node instanceof HTMLSelectElement)) return {error:'not a select'};
        const option = Array.prototype.find.call(node.options, item => item.value === request.value);
        if (!option || option.matches(':disabled')) return {error:'option unavailable'};
        node.selectedIndex = option.index;
        for (const type of ['input','change']) node.dispatchEvent(new Event(type, {bubbles:true}));
        return {ok:true};
    }
    if (!['focus','press','fill','type'].includes(request.op)) return {error:'unsupported interaction'};
    node.focus();
    if (document.activeElement !== node || !resolve(request.ref)) return {error:'focus failed'};
    if (request.op === 'focus' || request.op === 'press') return {ok:true};
    const editable = node instanceof HTMLTextAreaElement || (node instanceof HTMLInputElement &&
        ['text','search','tel','url','email','password','number'].includes(node.type));
    if (!node.isContentEditable && (!editable || node.readOnly)) return {error:'not editable'};
    if (request.op === 'fill') {
        if (node.isContentEditable) getSelection().selectAllChildren(node);
        else node.select();
    }
    return document.activeElement === node ? {ok:true} : {error:'focus lost'};
}
