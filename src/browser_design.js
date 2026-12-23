// Design mode (cmux's visual editing of the page): while it is on, the element under the
// pointer is outlined, a click selects it, and a small bar edits it: its text (the element
// takes typing), text color, background color, size, and Delete. Nothing is saved; a reload
// puts the page back. Run with true or false.
(on) => {
  const make = () => {
    const outline = document.createElement('div');
    outline.style.cssText = 'position:fixed;z-index:2147483646;pointer-events:none;display:none;'
      + 'border:2px dashed #d29922;border-radius:2px';
    const bar = document.createElement('div');
    bar.style.cssText = 'position:fixed;z-index:2147483647;top:8px;right:8px;display:none;'
      + 'gap:6px;align-items:center;padding:6px 8px;background:#161b22;color:#e6edf3;'
      + 'font:12px sans-serif;border:1px solid #30363d;border-radius:6px';

    const state = { on: false, picked: null };
    const control = (label, kind, act) => {
      const el = document.createElement(kind === 'color' ? 'input' : 'button');
      if (kind === 'color') el.type = 'color'; else el.textContent = label;
      el.title = label;
      el.dataset.aicDesign = '1';
      el.addEventListener(kind === 'color' ? 'input' : 'click', (e) => {
        e.stopPropagation();
        if (state.picked) act(state.picked, el.value);
      });
      bar.appendChild(el);
    };
    const size = (el, by) => {
      el.style.fontSize = (parseFloat(getComputedStyle(el).fontSize) + by) + 'px';
    };
    control('text color', 'color', (el, v) => { el.style.color = v; });
    control('background', 'color', (el, v) => { el.style.backgroundColor = v; });
    control('A-', 'button', (el) => size(el, -2));
    control('A+', 'button', (el) => size(el, 2));
    control('Delete', 'button', (el) => { el.remove(); state.picked = null; outline.style.display = 'none'; });

    const mine = (el) => el === bar || bar.contains(el) || el === outline;
    const frame = (el) => {
      const r = el.getBoundingClientRect();
      Object.assign(outline.style, { display: 'block', left: r.left + 'px', top: r.top + 'px',
        width: r.width + 'px', height: r.height + 'px' });
    };
    const over = (e) => {
      if (!mine(e.target) && !state.picked) frame(e.target);
    };
    const click = (e) => {
      if (mine(e.target)) return;
      e.preventDefault();
      e.stopPropagation();
      if (state.picked) state.picked.contentEditable = 'inherit';
      state.picked = e.target;
      state.picked.contentEditable = 'true';
      state.picked.focus();
      frame(state.picked);
      bar.style.display = 'flex';
    };
    const key = (e) => {
      if (e.key === 'Escape' && state.picked) {
        state.picked.contentEditable = 'inherit';
        state.picked = null;
        outline.style.display = 'none';
      }
    };
    state.set = (value) => {
      if (value === state.on) return;
      state.on = value;
      const act = value ? 'addEventListener' : 'removeEventListener';
      window[act]('mouseover', over, true);
      window[act]('click', click, true);
      window[act]('keydown', key, true);
      if (value) {
        document.documentElement.append(outline, bar);
      } else {
        if (state.picked) state.picked.contentEditable = 'inherit';
        state.picked = null;
        outline.remove();
        bar.remove();
      }
    };
    return state;
  };
  const state = window.__aicDesign || (window.__aicDesign = make());
  state.set(on);
  return on;
}
