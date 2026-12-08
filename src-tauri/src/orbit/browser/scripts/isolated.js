// Mundo isolado "tyba-orbit" (Fase 5, `fase5-navegador`): o que o agente
// lê da página. Roda num `WKContentWorld` próprio — a página não vê nada
// daqui (nem `__orbit`, nem as refs, nem o buffer), e daqui só se vê o DOM.
//
// Entra duas vezes, sempre idempotente: como user script no início do
// documento (para o buffer do console começar cedo) e no corpo de cada ação
// (página que carregou antes do user script). As refs `e<N>` ficam num `Map`
// deste mundo, nunca em atributo do DOM: a página não lê nem forja. Valem
// até o próximo snapshot ou a próxima página.
//
// Os argumentos chegam como argumento (`callAsyncJavaScript`), nunca
// interpolados. O retorno é dado: o core redige, corta e marca.
(() => {
  if (globalThis.__orbit) return;

  const MAX_NODES = 1500;
  const MAX_WALK = 6000;
  const MAX_NAME = 200;
  const MAX_TEXT = 300;
  const MAX_VALUE = 200;
  const MAX_CONSOLE = 200;
  const MAX_ENTRY = 500;

  // ── console ────────────────────────────────────────────────────────────
  const consoleBuf = [];
  let errors = 0;
  const describe = (v) => {
    if (typeof v === "string") return v;
    if (v instanceof Error) return v.stack || `${v.name}: ${v.message}`;
    try {
      return JSON.stringify(v);
    } catch {
      return String(v);
    }
  };
  const push = (level, text) => {
    if (level !== "warn") errors++;
    consoleBuf.push({ level, text: String(text).slice(0, MAX_ENTRY) });
    if (consoleBuf.length > MAX_CONSOLE) consoleBuf.shift();
  };
  window.addEventListener("__tyba_console", (e) => {
    const d = typeof e.detail === "string" ? e.detail : "";
    const i = d.indexOf(":");
    push(d.slice(0, i) === "warn" ? "warn" : "error", d.slice(i + 1));
  });
  window.addEventListener("error", (e) => {
    push("uncaught", e.message || describe(e.error) || "erro");
  });
  window.addEventListener("unhandledrejection", (e) => push("rejection", describe(e.reason)));

  // ── papel e nome ───────────────────────────────────────────────────────
  // A tag em maiúsculas também no XHTML (lá o `tagName` vem minúsculo).
  const tagOf = (el) => String(el.localName || el.tagName || "").toUpperCase();
  const squash = (s) =>
    String(s || "")
      .replace(/\s+/g, " ")
      .trim();
  const INPUT_ROLES = {
    button: "button",
    submit: "button",
    reset: "button",
    image: "button",
    checkbox: "checkbox",
    radio: "radio",
    range: "slider",
    number: "spinbutton",
    search: "searchbox",
  };
  const TAG_ROLES = {
    BUTTON: "button",
    SUMMARY: "button",
    TEXTAREA: "textbox",
    H1: "heading",
    H2: "heading",
    H3: "heading",
    H4: "heading",
    H5: "heading",
    H6: "heading",
    NAV: "navigation",
    MAIN: "main",
    FORM: "form",
    UL: "list",
    OL: "list",
    LI: "listitem",
    TABLE: "table",
    TR: "row",
    TD: "cell",
    TH: "columnheader",
    DIALOG: "dialog",
    OPTION: "option",
  };
  const INTERACTIVE = new Set([
    "link",
    "button",
    "textbox",
    "searchbox",
    "checkbox",
    "radio",
    "combobox",
    "listbox",
    "option",
    "slider",
    "spinbutton",
    "switch",
    "tab",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "treeitem",
  ]);
  // Papéis cujo nome já é o texto de dentro: não desce.
  const LEAF = new Set([...INTERACTIVE, "heading", "img"]);
  const SKIP = new Set([
    "SCRIPT",
    "STYLE",
    "NOSCRIPT",
    "TEMPLATE",
    "HEAD",
    "META",
    "LINK",
    "IFRAME",
    "OBJECT",
    "EMBED",
  ]);
  const TEXT_INPUTS = new Set(["text", "email", "password", "search", "tel", "url", "number", ""]);

  const hidden = (el) => {
    if (el.hidden || el.getAttribute("aria-hidden") === "true") return true;
    const s = getComputedStyle(el);
    return s.display === "none" || s.visibility === "hidden" || s.visibility === "collapse";
  };

  const roleOf = (el) => {
    const explicit = squash(el.getAttribute("role")).split(" ")[0];
    if (explicit) return explicit;
    const tag = tagOf(el);
    if (tag === "A" || tag === "AREA") return el.hasAttribute("href") ? "link" : "";
    if (tag === "INPUT") {
      const t = (el.getAttribute("type") || "text").toLowerCase();
      if (t === "hidden") return "";
      return INPUT_ROLES[t] || "textbox";
    }
    if (tag === "SELECT") return el.multiple || el.size > 1 ? "listbox" : "combobox";
    if (tag === "IMG") return el.getAttribute("alt") === "" ? "" : "img";
    if (el.isContentEditable && !(el.parentElement && el.parentElement.isContentEditable))
      return "textbox";
    return TAG_ROLES[tag] || "";
  };

  const textOf = (el) => squash(el.innerText !== undefined ? el.innerText : el.textContent);

  const nameOf = (el, role) => {
    const aria = squash(el.getAttribute("aria-label"));
    if (aria) return aria;
    const by = el.getAttribute("aria-labelledby");
    if (by) {
      const t = squash(
        by
          .split(/\s+/)
          .map((id) => {
            const r = document.getElementById(id);
            return r ? textOf(r) : "";
          })
          .join(" "),
      );
      if (t) return t;
    }
    const tag = tagOf(el);
    if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") {
      const type = (el.getAttribute("type") || "").toLowerCase();
      if (tag === "INPUT" && ["button", "submit", "reset"].includes(type))
        return squash(el.value) || (type === "submit" ? "Submit" : "");
      if (tag === "INPUT" && type === "image") return squash(el.getAttribute("alt"));
      if (el.labels && el.labels.length) {
        const t = squash([...el.labels].map(textOf).join(" "));
        if (t) return t;
      }
      return squash(
        el.getAttribute("placeholder") || el.getAttribute("title") || el.getAttribute("name"),
      );
    }
    if (tag === "IMG") return squash(el.getAttribute("alt") || el.getAttribute("title"));
    if (LEAF.has(role)) return textOf(el) || squash(el.getAttribute("title"));
    return squash(el.getAttribute("title"));
  };

  const isPassword = (el) =>
    tagOf(el) === "INPUT" && (el.getAttribute("type") || "").toLowerCase() === "password";

  const hrefOf = (el) => {
    const raw = el.getAttribute("href") || "";
    try {
      const u = new URL(raw, location.href);
      if (u.origin === location.origin) return u.pathname + u.search + u.hash;
      return u.href;
    } catch {
      return raw;
    }
  };

  // ── refs ───────────────────────────────────────────────────────────────
  let refs = new Map();
  let next = 1;
  const fail = (code, detail) => {
    const e = new Error(code);
    e.orbit = code;
    e.detail = detail || "";
    return e;
  };
  const element = (ref) => {
    const el = refs.get(String(ref));
    if (!el || !el.isConnected) throw fail("staleRef");
    return el;
  };
  const target = (el) => {
    const role = roleOf(el) || tagOf(el).toLowerCase();
    return { role, name: nameOf(el, role).slice(0, MAX_NAME) };
  };

  // ── snapshot ───────────────────────────────────────────────────────────
  const snapshot = () => {
    refs = new Map();
    next = 1;
    const nodes = [];
    let total = 0;
    let capped = false;
    const add = (n) => {
      total++;
      if (nodes.length < MAX_NODES) nodes.push(n);
    };
    const walk = (parent, depth) => {
      for (const child of parent.childNodes) {
        if (total >= MAX_WALK) {
          capped = true;
          return;
        }
        if (child.nodeType === 3) {
          const t = squash(child.data);
          if (t) add({ d: depth, role: "text", name: t.slice(0, MAX_TEXT) });
          continue;
        }
        if (child.nodeType !== 1 || SKIP.has(tagOf(child)) || hidden(child)) continue;
        const role = roleOf(child);
        if (!role) {
          walk(child, depth);
          continue;
        }
        const n = { d: depth, role, name: nameOf(child, role).slice(0, MAX_NAME) };
        if (role === "heading") {
          const lvl = Number(child.getAttribute("aria-level")) || Number(tagOf(child).slice(1));
          if (lvl) n.level = lvl;
        }
        if (role === "link") n.href = hrefOf(child);
        if (child.disabled || child.getAttribute("aria-disabled") === "true") n.disabled = true;
        if (role === "checkbox" || role === "radio" || role === "switch") {
          const aria = child.getAttribute("aria-checked");
          n.checked = aria ? aria === "true" : !!child.checked;
        }
        const expanded = child.getAttribute("aria-expanded");
        if (expanded) n.expanded = expanded === "true";
        if (isPassword(child)) n.secret = true;
        else if (tagOf(child) === "INPUT" || tagOf(child) === "TEXTAREA") {
          if (role === "textbox" || role === "searchbox" || role === "spinbutton")
            n.value = String(child.value || "").slice(0, MAX_VALUE);
        } else if (tagOf(child) === "SELECT") {
          n.value = squash([...child.selectedOptions].map((o) => o.text).join(", ")).slice(
            0,
            MAX_VALUE,
          );
        }
        if (INTERACTIVE.has(role)) {
          const r = `e${next++}`;
          refs.set(r, child);
          n.ref = r;
        }
        add(n);
        if (!LEAF.has(role)) walk(child, depth + 1);
      }
    };
    walk(document.body || document.documentElement, 0);
    return { nodes, total, capped };
  };

  // ── agir ───────────────────────────────────────────────────────────────
  // Eventos sintéticos (`isTrusted = false`): página que exige evento de
  // verdade não reage (limite aceito na v1).
  const usable = (el) => {
    if (hidden(el)) throw fail("hidden");
    if (el.disabled || el.getAttribute("aria-disabled") === "true") throw fail("disabled");
  };

  const click = (a) => {
    const el = element(a.ref);
    usable(el);
    el.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
    const r = el.getBoundingClientRect();
    if (r.width < 1 || r.height < 1) throw fail("hidden");
    const x = r.left + r.width / 2;
    const y = r.top + r.height / 2;
    if (x < 0 || y < 0 || x > innerWidth || y > innerHeight) throw fail("offscreen");
    // Não clica através de um overlay: o ponto central tem de cair nele (ou
    // no rótulo dele, o caso do checkbox escondido atrás do label).
    const hit = document.elementFromPoint(x, y);
    const label = hit && hit.closest ? hit.closest("label") : null;
    if (!hit || !(hit === el || el.contains(hit) || (label && label.control === el))) {
      if (!hit) throw fail("offscreen");
      const t = target(hit);
      throw fail("covered", `${t.role} "${t.name.slice(0, 80)}"`);
    }
    const base = {
      bubbles: true,
      cancelable: true,
      composed: true,
      clientX: x,
      clientY: y,
      button: 0,
      view: window,
    };
    // O que se clica, descrito antes: o clique pode trocar o texto dele.
    const clicked = target(el);
    const pointer = { ...base, pointerId: 1, pointerType: "mouse", isPrimary: true };
    el.dispatchEvent(new PointerEvent("pointerdown", { ...pointer, buttons: 1 }));
    el.dispatchEvent(new MouseEvent("mousedown", { ...base, buttons: 1, detail: 1 }));
    if (typeof el.focus === "function") el.focus({ preventScroll: true });
    el.dispatchEvent(new PointerEvent("pointerup", { ...pointer, buttons: 0 }));
    el.dispatchEvent(new MouseEvent("mouseup", { ...base, buttons: 0, detail: 1 }));
    el.dispatchEvent(new MouseEvent("click", { ...base, buttons: 0, detail: 1 }));
    return clicked;
  };

  const type = (a) => {
    const el = element(a.ref);
    usable(el);
    const text = String(a.text || "");
    const tag = tagOf(el);
    const typed = target(el);
    el.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
    if (typeof el.focus === "function") el.focus({ preventScroll: true });
    if (tag === "INPUT" || tag === "TEXTAREA") {
      const kind = (el.getAttribute("type") || "").toLowerCase();
      if (tag === "INPUT" && !TEXT_INPUTS.has(kind)) throw fail("notText");
      if (el.readOnly) throw fail("readOnly");
      // O setter nativo (o React escuta o `input` depois dele).
      const proto = tag === "INPUT" ? HTMLInputElement.prototype : HTMLTextAreaElement.prototype;
      Object.getOwnPropertyDescriptor(proto, "value").set.call(el, text);
      el.dispatchEvent(
        new InputEvent("input", {
          bubbles: true,
          composed: true,
          inputType: "insertText",
          data: text,
        }),
      );
      el.dispatchEvent(new Event("change", { bubbles: true }));
    } else if (el.isContentEditable) {
      const sel = getSelection();
      const range = document.createRange();
      range.selectNodeContents(el);
      sel.removeAllRanges();
      sel.addRange(range);
      document.execCommand("insertText", false, text);
    } else {
      throw fail("notText");
    }
    if (a.submit) {
      const form = el.form || (el.closest ? el.closest("form") : null);
      if (form && typeof form.requestSubmit === "function") form.requestSubmit();
      else if (form) form.submit();
      else
        for (const t of ["keydown", "keypress", "keyup"])
          el.dispatchEvent(
            new KeyboardEvent(t, {
              key: "Enter",
              code: "Enter",
              keyCode: 13,
              which: 13,
              bubbles: true,
              cancelable: true,
            }),
          );
    }
    return { ...typed, chars: [...text].length };
  };

  // ── Design Mode (B7) ───────────────────────────────────────────────────
  // Só leitura: nada rola, foca, despacha evento nem toca atributo. A
  // página não percebe (`elementFromPoint`, `getBoundingClientRect` e
  // `querySelectorAll` não disparam nada que ela escute).
  const MAX_SELECTOR = 160;
  const MAX_PAGE_TEXT = 20000;
  // Tetos da leitura do que cobrir: passou, o core não congela.
  const MAX_SCAN_ITEMS = MAX_NODES;
  const MAX_SCAN_WALK = 50000;
  const MAX_FRAME_DEPTH = 3;
  // Teto de todo o texto das partes juntas (cada parte tem MAX_PAGE_TEXT).
  const MAX_TEXT_TOTAL = 1000000;
  const box = (r) => ({
    x: Math.round(r.left),
    y: Math.round(r.top),
    w: Math.round(r.width),
    h: Math.round(r.height),
  });
  const CLASS_OK = /^[A-Za-z_][\w-]{0,23}$/;
  const unique = (sel) => {
    try {
      return document.querySelectorAll(sel).length === 1;
    } catch {
      return false;
    }
  };
  // Um passo do seletor: tag, até duas classes legíveis e, com irmão igual,
  // a posição entre os do mesmo tipo.
  const step = (el) => {
    let s = tagOf(el).toLowerCase();
    const classes = [...el.classList].filter((c) => CLASS_OK.test(c)).slice(0, 2);
    for (const c of classes) s += `.${CSS.escape(c)}`;
    const parent = el.parentElement;
    if (parent && [...parent.children].filter((c) => c.matches(s)).length > 1) {
      const sameTag = [...parent.children].filter((c) => tagOf(c) === tagOf(el));
      s += `:nth-of-type(${sameTag.indexOf(el) + 1})`;
    }
    return s;
  };
  // Seletor curto: sobe até ser único na página (ou até um `id` único),
  // no máximo 5 passos.
  const selectorOf = (el) => {
    const parts = [];
    let cur = el;
    while (cur && cur.nodeType === 1 && cur !== document.documentElement && parts.length < 5) {
      if (cur.id && CLASS_OK.test(cur.id) && unique(`#${CSS.escape(cur.id)}`)) {
        parts.unshift(`#${CSS.escape(cur.id)}`);
        break;
      }
      parts.unshift(step(cur));
      if (unique(parts.join(" > "))) break;
      cur = cur.parentElement;
    }
    return parts.join(" > ").slice(0, MAX_SELECTOR);
  };
  // O elemento que o dono quis dizer: o interativo mais próximo acima do
  // ponto (o `span` dentro do botão vira o botão), senão o próprio.
  const meant = (hit) => {
    let cur = hit;
    for (let i = 0; cur && cur.nodeType === 1 && i < 4; i++) {
      if (INTERACTIVE.has(roleOf(cur))) return cur;
      cur = cur.parentElement;
    }
    return hit;
  };
  // Elemento no ponto (x, y em px CSS da janela): papel, nome, retângulo e
  // seletor. Iframe de outra origem conta como um elemento só.
  const at = (a) => {
    const x = Number(a.x);
    const y = Number(a.y);
    if (!Number.isFinite(x) || !Number.isFinite(y)) throw fail("badPoint");
    if (x < 0 || y < 0 || x > innerWidth || y > innerHeight) throw fail("offscreen");
    const hit = document.elementFromPoint(x, y);
    if (!hit || hit === document.documentElement) throw fail("offscreen");
    const el = meant(hit);
    const role = roleOf(el) || tagOf(el).toLowerCase();
    const name = (nameOf(el, role) || (isPassword(el) ? "" : textOf(el))).slice(0, MAX_NAME);
    return { role, name, rect: box(el.getBoundingClientRect()), selector: selectorOf(el) };
  };
  // O que o print não pode mostrar: senha (também a revelada, pelo
  // autocomplete), cartão (`cc-*`), código de uso único e iframe de outra
  // origem vão sempre em `covers`; os outros campos à vista vão com o valor
  // em `fields` (o core cobre os que a redação pega). Entra em shadow root
  // aberto e em iframe da mesma origem. `text` é o texto à vista, para o
  // aviso de dado sensível; `scroll` deixa o core ver se a página se mexeu
  // entre as leituras. Passou de um teto: `capped` (o core não congela).
  const sensitive = () => {
    const covers = [];
    const fields = [];
    let walked = 0;
    let capped = false;
    const inView = (r) =>
      r.width > 0 && r.height > 0 && r.right > 0 && r.bottom > 0 && r.left < innerWidth && r.top < innerHeight;
    // Retângulo na janela de cima: `off` é o canto do documento do frame.
    const shift = (r, off) => ({
      left: r.left + off.x,
      top: r.top + off.y,
      right: r.right + off.x,
      bottom: r.bottom + off.y,
      width: r.width,
      height: r.height,
    });
    const add = (list, item) => {
      if (covers.length + fields.length >= MAX_SCAN_ITEMS) capped = true;
      else list.push(item);
    };
    const secretKind = (el) => {
      if (isPassword(el)) return true;
      const tokens = String(el.getAttribute("autocomplete") || "")
        .toLowerCase()
        .split(/\s+/);
      // Senha revelada (`type=text` com autocomplete de senha) conta como senha.
      return tokens.some(
        (t) =>
          t.startsWith("cc-") ||
          t === "one-time-code" ||
          t === "current-password" ||
          t === "new-password",
      );
    };
    const FIELD = new Set(["INPUT", "TEXTAREA", "SELECT"]);
    // Conteúdo embutido que o mundo isolado não percorre: coberto inteiro.
    const OPAQUE = new Set(["OBJECT", "EMBED"]);
    // O texto de cada parte (página, iframe, shadow root) com teto próprio;
    // passou do teto total, o core avisa (C6) sem ler o resto.
    const texts = [];
    let textTotal = 0;
    let textCapped = false;
    const addText = (t) => {
      const part = String(t || "").slice(0, MAX_PAGE_TEXT);
      if (!part) return;
      if (textTotal + part.length > MAX_TEXT_TOTAL) {
        textCapped = true;
        return;
      }
      textTotal += part.length;
      texts.push(part);
    };
    // Um elemento que a página escala, gira ou aproxima (transform ou zoom,
    // nele ou num ancestral): o retângulo na tela não bate com o tamanho do
    // layout.
    const scaled = (el, r) =>
      Math.abs(r.width - el.offsetWidth) > 1 || Math.abs(r.height - el.offsetHeight) > 1;
    const field = (el, off) => {
      if (tagOf(el) === "INPUT" && (el.getAttribute("type") || "").toLowerCase() === "hidden") return;
      const r = shift(el.getBoundingClientRect(), off);
      if (!inView(r)) return;
      if (secretKind(el)) return add(covers, box(r));
      const value =
        tagOf(el) === "SELECT"
          ? [...el.selectedOptions].map((o) => o.text).join(", ")
          : tagOf(el) === "INPUT" || tagOf(el) === "TEXTAREA"
            ? String(el.value || "")
            : String(el.textContent || "");
      if (value.trim()) add(fields, { rect: box(r), value: value.slice(0, MAX_VALUE * 10) });
    };
    // Iframe da mesma origem é percorrido; de outra origem (ou que o mundo
    // isolado não lê, ou fundo demais) sai coberto inteiro.
    const frame = (el, off, depth) => {
      const r = shift(el.getBoundingClientRect(), off);
      if (!inView(r)) return;
      let doc = null;
      try {
        doc = el.contentDocument;
      } catch {
        doc = null;
      }
      if (!doc || !doc.documentElement || depth >= MAX_FRAME_DEPTH) return add(covers, box(r));
      // Iframe escalado (transform, zoom): as posições de dentro não batem
      // com a tela. Falha fechado: cobre inteiro.
      const cs = getComputedStyle(el);
      const padL = parseFloat(cs.paddingLeft) || 0;
      const padR = parseFloat(cs.paddingRight) || 0;
      const view = doc.defaultView;
      const innerW = el.clientWidth - padL - padR;
      if (scaled(el, r) || !view || Math.abs(view.innerWidth - innerW) > 1) return add(covers, box(r));
      // O conteúdo começa dentro da borda e do padding do iframe.
      const inner = {
        x: r.left + el.clientLeft + padL,
        y: r.top + el.clientTop + (parseFloat(cs.paddingTop) || 0),
      };
      walk(doc.documentElement, inner, depth + 1);
      if (doc.body) addText(textOf(doc.body));
    };
    // Todo elemento do documento e dos shadow roots abertos, com teto.
    const walk = (root, off, depth) => {
      const stack = [root];
      while (stack.length) {
        const node = stack.pop();
        if (++walked > MAX_SCAN_WALK) {
          capped = true;
          return;
        }
        if (node.nodeType === 1) {
          if (FIELD.has(tagOf(node)) || node.hasAttribute("contenteditable")) field(node, off);
          const tag = tagOf(node);
          if (tag === "IFRAME" || tag === "FRAME") frame(node, off, depth);
          if (OPAQUE.has(tag)) {
            const r = shift(node.getBoundingClientRect(), off);
            if (inView(r)) add(covers, box(r));
          }
          if (node.shadowRoot) {
            stack.push(node.shadowRoot);
            addText(squash(node.shadowRoot.textContent));
          }
        }
        for (let c = node.lastElementChild; c; c = c.previousElementSibling) stack.push(c);
      }
    };
    const body = document.body || document.documentElement;
    addText(textOf(body));
    walk(document.documentElement, { x: 0, y: 0 }, 0);
    return {
      viewport: { w: innerWidth, h: innerHeight },
      scroll: { x: scrollX, y: scrollY },
      covers,
      fields,
      capped,
      text: texts.join("\n"),
      textCapped,
    };
  };

  const ACTIONS = {
    snapshot,
    click,
    type,
    at,
    sensitive,
    // Só a url e o título (o envelope do `run` traz): depois de assentar.
    where: () => ({}),
    console: () => ({ entries: consoleBuf.slice() }),
  };

  globalThis.__orbit = {
    async run(action, args) {
      const page = { url: location.href, title: document.title };
      const fn = ACTIONS[action];
      if (!fn) return { error: "unknownAction", ...page, errors };
      try {
        const ok = await fn(args || {});
        return { ok, ...page, errors };
      } catch (e) {
        if (e && e.orbit) return { error: e.orbit, detail: e.detail, ...page, errors };
        return { error: "script", detail: String((e && e.message) || e).slice(0, 200), ...page, errors };
      }
    },
  };
})();
