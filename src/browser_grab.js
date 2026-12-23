// Grab mode (cmux's React Grab, written here so it needs no download): while it is on, the
// element under the pointer is outlined, and a click copies what an agent needs to find it
// (its selector, text, markup and, in a React page, the component and file) instead of
// clicking. The app puts the text on the clipboard. Run with true or false.
(on) => {
  const make = () => {
    const box = document.createElement('div');
    box.style.cssText = 'position:fixed;z-index:2147483647;pointer-events:none;display:none;'
      + 'border:2px solid #388bfd;background:rgba(56,139,253,.15);border-radius:2px';

    const selector = (el) => {
      const parts = [];
      for (; el && el.nodeType === 1 && el !== document.documentElement; el = el.parentElement) {
        if (el.id) { parts.unshift('#' + CSS.escape(el.id)); break; }
        const same = [...el.parentElement.children].filter(c => c.tagName === el.tagName);
        const nth = same.length > 1 ? ':nth-of-type(' + (same.indexOf(el) + 1) + ')' : '';
        parts.unshift(el.tagName.toLowerCase() + nth);
      }
      return parts.join(' > ');
    };

    const component = (el) => {
      const key = Object.keys(el).find(k => k.startsWith('__reactFiber$'));
      for (let fiber = key && el[key]; fiber; fiber = fiber.return) {
        if (typeof fiber.type === 'function') {
          const at = fiber._debugSource;
          const where = at ? ' (' + at.fileName + ':' + at.lineNumber + ')' : '';
          return (fiber.type.displayName || fiber.type.name || 'Anonymous') + where;
        }
      }
      return '';
    };

    const describe = (el) => {
      const lines = [selector(el)];
      const text = (el.innerText || '').replace(/\s+/g, ' ').trim().slice(0, 200);
      if (text) lines.push('text: ' + text);
      const react = component(el);
      if (react) lines.push('react: ' + react);
      lines.push('html: ' + el.outerHTML.replace(/\s+/g, ' ').slice(0, 600));
      return lines.join('\n');
    };

    const state = { on: false, last: '' };
    const move = (e) => {
      const r = e.target.getBoundingClientRect();
      Object.assign(box.style, { display: 'block', left: r.left + 'px', top: r.top + 'px',
        width: r.width + 'px', height: r.height + 'px' });
    };
    const click = (e) => {
      e.preventDefault();
      e.stopPropagation();
      state.last = describe(e.target);
      chrome.webview.postMessage(JSON.stringify({ aic: 'grab', text: state.last }));
      box.style.background = 'rgba(63,185,80,.35)';
      setTimeout(() => { box.style.background = 'rgba(56,139,253,.15)'; }, 300);
    };
    state.set = (value) => {
      if (value === state.on) return;
      state.on = value;
      const act = value ? 'addEventListener' : 'removeEventListener';
      window[act]('mousemove', move, true);
      window[act]('click', click, true);
      if (value) document.documentElement.appendChild(box); else box.remove();
    };
    return state;
  };
  const state = window.__aicGrab || (window.__aicGrab = make());
  state.set(on);
  return on;
}
