// The page helper for `aiconsole browser` (see 15.7 in browser.rs). The app runs this function
// in the page for each command, given the request's params and the command's name as `op`.
// Elements are found by CSS selector, or by a ref like e3 from the last snapshot.
async (a) => {
  const refs = window.__aicRefs || (window.__aicRefs = new Map());

  // 1. Finding elements

  const find = (s) => {
    if (!s) throw new Error('which element? give a selector or a ref like e3');
    const ref = /^(?:@|ref=)?(e\d+)$/.exec(s);
    const el = ref ? refs.get(ref[1]) : document.querySelector(s);
    if (!el || !el.isConnected) {
      const why = ref ? 'no element ' + s + ' now; take a new snapshot' : 'nothing matches ' + s;
      throw new Error(why);
    }
    return el;
  };

  const shown = (el) => {
    const box = el.getBoundingClientRect();
    const style = getComputedStyle(el);
    return box.width > 0 && box.height > 0 && style.visibility !== 'hidden'
      && style.display !== 'none';
  };

  const clean = (text) => (text || '').replace(/\s+/g, ' ').trim().slice(0, 100);

  // 2. The snapshot: the page as a tree of roles and names, each with a ref

  const ROLES = {
    A: 'link', BUTTON: 'button', TEXTAREA: 'textbox', SELECT: 'combobox', IMG: 'img',
    H1: 'heading', H2: 'heading', H3: 'heading', H4: 'heading', H5: 'heading', H6: 'heading',
    NAV: 'navigation', MAIN: 'main', HEADER: 'banner', FOOTER: 'contentinfo', FORM: 'form',
    UL: 'list', OL: 'list', LI: 'listitem', TABLE: 'table', TR: 'row', TD: 'cell',
    TH: 'columnheader', DIALOG: 'dialog', SUMMARY: 'button', P: 'paragraph', LABEL: 'label',
  };
  const INPUTS = {
    checkbox: 'checkbox', radio: 'radio', button: 'button', submit: 'button', reset: 'button',
    range: 'slider', search: 'searchbox', hidden: '',
  };
  const ACTIVE = ['link', 'button', 'textbox', 'searchbox', 'combobox', 'checkbox', 'radio',
    'slider', 'tab', 'menuitem', 'option', 'switch'];
  const NAMED_BY_TEXT = ['link', 'button', 'heading', 'tab', 'menuitem', 'option', 'cell',
    'columnheader', 'label', 'listitem'];
  const LEAVES = ['link', 'button', 'heading', 'textbox', 'searchbox', 'combobox', 'option',
    'img', 'label'];

  const role = (el) => {
    if (el.getAttribute('role')) return el.getAttribute('role');
    if (el.tagName === 'INPUT') return INPUTS[el.type] ?? 'textbox';
    if (el.tagName === 'A' && !el.hasAttribute('href')) return '';
    return ROLES[el.tagName] || '';
  };

  const name = (el, r) => {
    const by = el.getAttribute('aria-labelledby');
    const labelled = by && by.split(' ').map(id => document.getElementById(id)?.textContent)
      .join(' ');
    const label = el.labels && el.labels[0] && el.labels[0].textContent;
    return clean(el.getAttribute('aria-label') || labelled || label || el.getAttribute('alt')
      || el.getAttribute('title') || el.getAttribute('placeholder')
      || (NAMED_BY_TEXT.includes(r) ? el.innerText : ''));
  };

  const snapshot = (o) => {
    refs.clear();
    const lines = [];
    const most = o.max_depth ? Number(o.max_depth) : Infinity;
    let count = 0;

    const walk = (el, depth) => {
      if (['SCRIPT', 'STYLE', 'NOSCRIPT', 'TEMPLATE'].includes(el.tagName) || !shown(el)) return;
      const r = role(el);
      const active = ACTIVE.includes(r) || el.hasAttribute('onclick');
      const label = name(el, r);
      const listed = o.interactive ? active : (r || active) && (!o.compact || label || active);
      let inside = depth;

      if (listed && depth < most) {
        const ref = 'e' + (++count);
        refs.set(ref, el);
        let line = '  '.repeat(o.interactive ? 0 : depth) + '- ' + (r || 'generic');
        if (label) line += ' "' + label.replace(/"/g, '\\"') + '"';
        line += ' [ref=' + ref + ']';
        if (r === 'heading') line += ' [level=' + el.tagName.slice(1) + ']';
        if (['textbox', 'searchbox', 'combobox', 'slider'].includes(r) && el.value) {
          line += ' value="' + clean(el.value) + '"';
        }
        if (el.checked) line += ' [checked]';
        if (el.disabled) line += ' [disabled]';
        lines.push(line);
        inside = depth + 1;
        if (LEAVES.includes(r)) return;
      }

      for (const child of el.childNodes) {
        if (child.nodeType === 1) {
          walk(child, inside);
        } else if (child.nodeType === 3 && !o.interactive && inside < most) {
          const words = clean(child.textContent);
          if (words) lines.push('  '.repeat(inside) + '- text: ' + words);
        }
      }
    };

    walk(o.selector ? find(o.selector) : document.body, 0);
    return lines.join('\n');
  };

  // 3. Acting on elements

  const setValue = (el, value) => {
    if (el.isContentEditable) {
      el.textContent = value;
    } else {
      // The prototype's own setter, so frameworks that watch the value hear the change.
      const setter = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(el), 'value')?.set;
      if (setter) setter.call(el, value); else el.value = value;
    }
    el.dispatchEvent(new Event('input', { bubbles: true }));
    el.dispatchEvent(new Event('change', { bubbles: true }));
  };

  const mouse = (el, type) => el.dispatchEvent(new MouseEvent(type, {
    bubbles: true, cancelable: true, view: window, detail: type === 'dblclick' ? 2 : 1,
  }));

  const visit = (el) => {
    el.scrollIntoView({ block: 'center', inline: 'center' });
    return el;
  };

  // 4. The commands

  const commands = {
    after: () => true,

    snapshot: () => ({ title: document.title, url: location.href, text: snapshot(a) }),

    click: () => {
      visit(find(a.selector)).click();
      return true;
    },

    dblclick: () => {
      const el = visit(find(a.selector));
      el.click();
      el.click();
      mouse(el, 'dblclick');
      return true;
    },

    hover: () => {
      const el = visit(find(a.selector));
      ['pointerover', 'mouseover', 'pointermove', 'mousemove'].forEach(type => mouse(el, type));
      return true;
    },

    // DevTools sets a file input's files without telling the page, so say it, as a picked file
    // would.
    announce_file_input: () => {
      const el = window.__aicFileInput;
      ['input', 'change'].forEach(type => el.dispatchEvent(new Event(type, { bubbles: true })));
      return el.files.length;
    },

    // Keeps the element for the upload command, which hands it to DevTools.
    locate_file_input: () => {
      const el = find(a.selector);
      if (el.tagName !== 'INPUT' || el.type !== 'file') {
        throw new Error(a.selector + ' is not a file input');
      }
      window.__aicFileInput = el;
      return true;
    },

    focus: () => {
      const el = visit(find(a.selector));
      el.focus();
      return document.activeElement === el;
    },

    check: () => {
      const el = find(a.selector);
      if (!el.checked) visit(el).click();
      return el.checked;
    },

    uncheck: () => {
      const el = find(a.selector);
      if (el.checked) visit(el).click();
      return !el.checked;
    },

    scroll_into_view: () => {
      visit(find(a.selector));
      return true;
    },

    fill: () => {
      const el = visit(find(a.selector));
      el.focus();
      setValue(el, a.text ?? '');
      return true;
    },

    select: () => {
      const el = find(a.selector);
      const option = [...el.options].find(o => o.value === a.value || o.text.trim() === a.value);
      if (!option) throw new Error('no option ' + a.value + ' in ' + a.selector);
      el.value = option.value;
      el.dispatchEvent(new Event('input', { bubbles: true }));
      el.dispatchEvent(new Event('change', { bubbles: true }));
      return option.value;
    },

    scroll: () => {
      const target = a.selector ? find(a.selector) : window;
      target.scrollBy(Number(a.dx || 0), Number(a.dy || 0));
      return { x: scrollX, y: scrollY };
    },

    addscript: () => (0, eval)(a.text || ''),

    addstyle: () => {
      const style = document.createElement('style');
      style.textContent = a.text || '';
      document.head.appendChild(style);
      return true;
    },

    get: () => {
      switch (a.what) {
        case 'text': return (a.selector ? find(a.selector) : document.body).innerText;
        case 'html':
          return a.selector ? find(a.selector).outerHTML : document.documentElement.outerHTML;
        case 'value': return find(a.selector).value;
        case 'attr': return find(a.selector).getAttribute(a.attr || a.name);
        case 'count': return document.querySelectorAll(a.selector).length;
        case 'box': {
          const box = find(a.selector).getBoundingClientRect();
          return { x: box.x, y: box.y, width: box.width, height: box.height };
        }
        case 'styles': {
          const style = getComputedStyle(find(a.selector));
          if (a.property) return style.getPropertyValue(a.property);
          const some = ['color', 'background-color', 'display', 'font-size', 'visibility'];
          return Object.fromEntries(some.map(p => [p, style.getPropertyValue(p)]));
        }
        default:
          throw new Error('get what? title, url, text, html, value, attr, count, box or styles');
      }
    },

    // Something missing is not visible, enabled or checked, rather than an error.
    is: () => {
      const ref = /^(?:@|ref=)?e\d+$/.test(a.selector || '');
      const el = ref ? find(a.selector) : a.selector && document.querySelector(a.selector);
      switch (a.what) {
        case 'visible': return !!el && shown(el);
        case 'enabled': return !!el && !el.disabled;
        case 'checked': return !!el && !!el.checked;
        default: throw new Error('is what? visible, enabled or checked');
      }
    },

    wait: async () => {
      const ms = Number(a.timeout_ms || 10000);
      const until = Date.now() + ms;
      const met = async () => {
        if (a.selector) {
          const el = document.querySelector(a.selector);
          return !!el && shown(el);
        }
        if (a.text) return (document.body?.innerText || '').includes(a.text);
        if (a.url_contains) return location.href.includes(a.url_contains);
        if (a.function) return !!(await (0, eval)(a.function));
        if (a.load_state) {
          const early = ['interactive', 'domcontentloaded'].includes(a.load_state);
          return early ? document.readyState !== 'loading' : document.readyState === 'complete';
        }
        const what = '--selector, --text, --url-contains, --function or --load-state';
        throw new Error('wait for what? ' + what);
      };
      while (!(await met())) {
        if (Date.now() > until) throw new Error('timed out after ' + ms + ' ms');
        await new Promise(done => setTimeout(done, 100));
      }
      return true;
    },
  };

  const run = commands[a.op];
  if (!run) throw new Error('unknown browser command: ' + a.op);
  const value = await run();
  return a.snapshot_after ? { value, snapshot: snapshot({}) } : value;
}
