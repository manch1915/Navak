// Fixed, synchronous snapshot of the finished diagram in the top document.
(() => {
    try {
        const source = document.querySelector("pre.mermaid[data-processed=true] > svg");
        if (window !== window.top || !source || globalThis.mermaid?.mermaidAPI.getSiteConfig().securityLevel !== "strict") {
            throw Error("No rendered Mermaid diagram");
        }
        const ns = "http://www.w3.org/2000/svg";
        const box = source.viewBox.baseVal;
        const width = Math.ceil(box.width), height = Math.ceil(box.height);
        if (![box.x, box.y, width, height].every(Number.isFinite) || width < 1 || height < 1 ||
            width > 2048 || height > 2048 || width * height > 1048576) {
            throw Error("Diagram exceeds export dimensions");
        }
        const allowed = new Set("svg g defs marker path rect circle ellipse line polyline polygon text tspan title desc linearGradient radialGradient stop".split(" "));
        const geometry = "id class x y x1 x2 y1 y2 cx cy r rx ry dx dy d points transform width height viewBox preserveAspectRatio refX refY markerWidth markerHeight markerUnits orient offset gradientUnits gradientTransform fx fy textLength lengthAdjust".split(" ");
        const presentation = "display visibility color opacity fill fill-rule fill-opacity stroke stroke-width stroke-opacity stroke-linecap stroke-linejoin stroke-miterlimit stroke-dasharray stroke-dashoffset marker-start marker-end font-family font-size font-style font-weight text-anchor dominant-baseline alignment-baseline letter-spacing stop-color stop-opacity".split(" ");
        const doc = document.implementation.createDocument(ns, "svg");
        let nodes = 0, estimate = 0;
        function limit(n) {
            estimate += n;
            if (estimate > 524288) throw Error("Diagram exceeds SVG byte limit");
        }
        function put(element, key, value) {
            if (value.length > 32768) throw Error("Oversized SVG attribute");
            limit(key.length + value.length + 4);
            element.setAttribute(key, value);
        }
        function paintReference(value) {
            const match = /^url\((?:"([^"]+)"|'([^']+)'|([^()'"]+))\)$/.exec(value);
            if (!match) throw Error("Unsupported SVG paint reference");
            const ref = new URL(match[1] || match[2] || match[3], document.URL);
            const fragment = ref.hash.slice(1);
            ref.hash = "";
            if (ref.href !== document.URL || !/^[a-zA-Z0-9_.:-]+$/.test(fragment)) {
                throw Error("Diagram refers outside its SVG");
            }
            return "url(#" + fragment + ")";
        }
        function copy(node, parent, depth) {
            if (++nodes > 4096 || depth > 48) throw Error("Diagram exceeds SVG complexity limit");
            if (node.nodeType === Node.TEXT_NODE) {
                if (["text", "tspan", "title", "desc"].includes(parent.localName)) {
                    limit(node.length);
                    parent.append(doc.createTextNode(node.data));
                }
                return;
            }
            if (node.nodeType !== Node.ELEMENT_NODE || node.localName === "style") return;
            // Mermaid installs spare filter definitions even when no painted node uses them.
            // A referenced filter is still rejected below; only its fixed CSS box shadow is copied.
            if (node.localName === "filter" && node.parentElement?.localName === "defs") return;
            const name = node.localName === "a" ? "g" : node.localName;
            if (node.namespaceURI !== ns || !allowed.has(name) || (name === "svg" && node !== source)) {
                throw Error("Diagram contains unsupported SVG content");
            }
            if (name.endsWith("Gradient") && (node.hasAttribute("href") || node.hasAttribute("xlink:href"))) {
                throw Error("Inherited SVG gradients are unsupported");
            }
            const element = node === source ? doc.documentElement : doc.createElementNS(ns, name);
            limit(name.length * 2 + 6);
            if (parent) parent.append(element);
            for (const key of geometry) {
                if (node.hasAttribute(key)) put(element, key, node.getAttribute(key));
            }
            const css = getComputedStyle(node);
            const filter = css.getPropertyValue("filter").trim();
            if (filter && filter !== "none") {
                const shadow = /^drop-shadow\(rgb\((\d{1,3}), (\d{1,3}), (\d{1,3})\) 1px 2px 2px\)$/.exec(filter);
                if (name !== "rect" || !shadow || shadow.slice(1).some(c => Number(c) > 255)) {
                    throw Error("Unsupported SVG filter");
                }
                const rgb = shadow.slice(1).map(c => Number(c).toString(16).padStart(2, "0")).join("");
                put(element, "filter", "drop-shadow(#" + rgb + " 1px 2px 2px)");
            }
            for (const effect of ["clip-path", "mask-image", "marker-mid"]) {
                const value = css.getPropertyValue(effect);
                if (value && value !== "none") throw Error("Unsupported SVG effect");
            }
            for (const key of presentation) {
                let value = css.getPropertyValue(key).trim();
                if (value.startsWith("url(")) value = paintReference(value);
                if (value) put(element, key, value);
            }
            for (let child = node.firstChild; child; child = child.nextSibling) copy(child, element, depth + 1);
        }
        copy(source, null, 0);
        doc.documentElement.setAttribute("width", String(width));
        doc.documentElement.setAttribute("height", String(height));
        const svg = new XMLSerializer().serializeToString(doc.documentElement);
        if (new TextEncoder().encode(svg).length > 524288) throw Error("Diagram exceeds SVG byte limit");
        return {svg, width, height};
    } catch (error) {
        return {error: String(error.message).slice(0, 160)};
    }
})()
