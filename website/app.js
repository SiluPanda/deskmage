(() => {
  'use strict';
  const $ = (s, el = document) => el.querySelector(s);
  const $$ = (s, el = document) => [...el.querySelectorAll(s)];
  const calm = matchMedia('(prefers-reduced-motion: reduce)');

  // ---------------------------------------------------------------- the labyrinth
  // Rings in the shape of the pointer in the logo, with gates and dead ends.
  // The picture in index.html is maze(356).walls, and the route from its door to the pointer.
  const Q = Math.SQRT2, W = 880, H = 760, P = 26.5, K = 16, N = 31, IN = H / 2;
  const X = K * P, Y = 258, L = 188, M = 140, GATE = .62;
  const thick = (k, j) => (1.1 + 14 * Math.max(0, 1 - (k - 1) / 17) ** 2) * [1, .95, 1, 1.05][j];
  // Side 0 is the long left edge, 1 runs under the tail, 2 under the wing, 3 is the slope
  const S = X + Y + L, D = X - Y, B = Y + M, TURN = [1, 1, 1, -1];
  const unit = (j) => (j % 2 ? P / Q : P);
  const mid = (k) => (k + .5) * P;
  // The point on side j, d outside the pointer, t along the side
  const at = (j, t, d) => {
    const s = S / 2 + d / Q, e = D / 2 + d / Q;
    return [[X - d, t], [s + t, s - t], [t, B + d], [t + e, t - e]][j];
  };
  const along = (j, [x, y]) => [y, (x - y) / 2, x, (x + y) / 2][j];
  // Where side j - 1, a outside, meets side j, b outside
  const corner = (j, a, b) => [
    [X - b, X - b - D - a * Q], [X - a, S + b * Q - X + a],
    [S + a * Q - B - b, B + b], [D + b * Q + B + a, B + a]][j];
  const joined = (j, d) => { const [x, y] = corner(j, d, d); return x > 0 && x < W && y > 0 && y < H; };
  // The part of side j that is in the picture
  const span = (j, d) => {
    const ends = [along(j, corner(j, d, d)), along(j, corner((j + 1) % 4, d, d))].sort((a, b) => a - b);
    const s = S / 2 + d / Q, e = D / 2 + d / Q;
    const [lo, hi] = [[0, X < d ? 0 : H], [Math.max(-s, s - H), Math.min(W - s, s)],
      [0, B + d > H ? 0 : W], [Math.max(-e, e), Math.min(W - e, H + e)]][j];
    const a = Math.max(ends[0], lo), b = Math.min(ends[1], hi);
    return b - a > 1 ? [a, b] : null;
  };

  function maze(seed) {
    const random = () => (seed = (seed * 1664525 + 1013904223) >>> 0) / 4294967296;
    const group = [0], stubs = [], lanes = {};
    const root = (a) => (group[a] === a ? a : (group[a] = root(group[a])));
    const add = () => group.push(group.length) - 1;
    for (let k = 1; k <= N; k++) {
      const d = mid(k), seen = [0, 1, 2, 3].map((j) => span(j, d));
      const linked = (j) => seen[j] && seen[(j + 3) % 4] && joined(j, d);
      const start = Math.max(0, [0, 1, 2, 3].findIndex((j) => !linked(j)));
      let id;
      for (let n = 0; n < 4; n++) {
        const j = (start + n) % 4, v = seen[j], u = unit(j), list = lanes[k + '.' + j] = [];
        if (!v) continue;
        if (!n || !linked(j)) id = add();
        const [first, end] = TURN[j] > 0 ? v : [v[1], v[0]];
        for (let a = first; ;) {
          const c = a + TURN[j] * (7 + random() * 12) * u, last = (end - c) * TURN[j] < 2.5 * u;
          list.push([Math.min(a, last ? end : c), Math.max(a, last ? end : c), id]);
          if (last) break;
          stubs.push([k, j, c]); id = add(); a = c;
        }
      }
    }
    // Every wall offers places for a gate. A random spanning tree opens some of them,
    // so there is exactly one way between any two places.
    const places = [];
    for (let k = 1; k <= N; k++) for (let j = 0; j < 4; j++) {
      if (k === 1 && j !== 2) continue; // the pointer is reached from below its wing, as in the logo
      const u = unit(j);
      for (const a of k > 1 ? lanes[k - 1 + '.' + j] : [[...span(j, P / 2), 0]]) for (const b of lanes[k + '.' + j]) {
        const x = Math.max(a[0], b[0]) + 1.1 * u, y = Math.min(a[1], b[1]) - 1.1 * u;
        for (let t = x + random() * 2 * u; t < y; t += (2 + random() * 3) * u) places.push({ k, j, t, a: a[2], b: b[2], order: random() });
      }
    }
    const open = [], next = group.map(() => []);
    for (const g of places.sort((a, b) => a.order - b.order)) {
      const a = root(g.a), b = root(g.b);
      if (a === b) continue;
      group[a] = b; open.push(g); next[g.a].push([g.b, g]); next[g.b].push([g.a, g]);
    }

    const first = lanes[K - 1 + '.0'].find((v) => v[0] < IN - P && v[1] > IN + P);
    if (!first || root(first[2]) !== root(0)) return null;
    const door = { k: K, j: 0, t: IN, id: first[2] }, home = { k: 0, id: 0 };

    // No dead end between two places of one corridor, going round in this direction
    const free = (k, g, h, dir) => {
      for (let j = g.j, t = g.t; ; j = (j + dir + 4) % 4, t = TURN[j] * dir > 0 ? -1e9 : 1e9) {
        const s = TURN[j] * dir, there = j === h.j && (h.t - t) * s >= 0;
        if (stubs.some(([a, b, c]) => a === k && b === j && (c - t) * s > 0 && (!there || (h.t - c) * s > 0))) return false;
        if (there) return true;
        if (!joined(dir > 0 ? (j + 1) % 4 : j, mid(k))) return false;
      }
    };
    // The way from one place to another, along the middle of the corridors
    const route = (from, to) => {
      const back = { [from.id]: 0 }, todo = [from.id];
      while (todo.length) { const a = todo.shift(); for (const [b, g] of next[a]) if (!(b in back)) { back[b] = [a, g]; todo.push(b); } }
      if (!(to.id in back)) return null;
      const gates = [];
      for (let a = to.id; back[a]; a = back[a][0]) gates.unshift(back[a][1]);
      let k = from.k, g = from;
      const line = [];
      if (from === door) { line.push([0, IN]); k = K - 1; }
      for (const h of [...gates, to]) {
        const d = mid(k);
        if (k === 0) line.push(at(...(h === to ? [g.j, g.t] : [h.j, h.t]), 0));
        else {
          line.push(at(g.j, g.t, d));
          const dir = free(k, g, h, 1) ? 1 : -1;
          for (let j = g.j; j !== h.j; j = (j + dir + 4) % 4) { const n = dir > 0 ? (j + 1) % 4 : j; line.push(corner(n, d, d)); }
          line.push(at(h.j, h.t, d));
        }
        if (h !== to) k = h.k === k ? k - 1 : h.k;
        g = h;
      }
      return line;
    };

    // Walls are filled bands with square corners: thick near the pointer, thin far away
    let walls = '';
    const band = (...p) => { walls += 'M' + p.map((v) => v.map((n) => +n.toFixed(1)).join(' ')).join('L') + 'Z'; };
    for (let k = 1; k <= N; k++) for (let j = 0; j < 4; j++) {
      const v = span(j, k * P), n = (j + 1) % 4, b = (j + 3) % 4, c = k * P, w = (j) => thick(k, j) / 2;
      if (!v) continue;
      const i = c - w(j), e = c + w(j), h = GATE * unit(j), far = 2 * P;
      let a = [corner(j, c - w(b), i), corner(j, c + w(b), e)], z = [corner(n, i, c - w(n)), corner(n, e, c + w(n))];
      if (TURN[j] < 0) [a, z] = [z, a];
      if (along(j, a[0]) < v[0] - far) a = [at(j, v[0] - far, i), at(j, v[0] - far, e)];
      if (along(j, z[0]) > v[1] + far) z = [at(j, v[1] + far, i), at(j, v[1] + far, e)];
      for (const t of open.filter((g) => g.k === k && g.j === j).map((g) => g.t).concat(k === K && !j ? IN : []).sort((a, b) => a - b)) {
        band(a[0], a[1], at(j, t - h, e), at(j, t - h, i));
        a = [at(j, t + h, i), at(j, t + h, e)];
      }
      band(a[0], a[1], z[1], z[0]);
    }
    for (const [k, j, t] of stubs) {
      const h = (thick(k, j) + thick(k + 1, j)) / 4 * unit(j) / P, a = k * P, b = a + P;
      band(at(j, t - h, a), at(j, t - h, b), at(j, t + h, b), at(j, t + h, a));
    }

    // Everywhere the pointer can go
    const spots = [];
    for (const [key, list] of Object.entries(lanes)) for (const [a, b, id] of list) {
      const [k, j] = key.split('.').map(Number);
      if (root(id) === root(0)) for (let t = a + unit(j) / 2; t <= b - unit(j) / 2; t += unit(j) / 2) spots.push({ k, j, t, id, p: at(j, t, mid(k)) });
    }
    return { walls, route, spots, door, home };
  }
  const size = (line) => line.reduce((n, p, i) => (i ? n + Math.hypot(p[0] - line[i - 1][0], p[1] - line[i - 1][1]) : 0), 0);

  // ---------------------------------------------------------------- the first screen
  // A line leaves the headline, and the pointer finds the way through the maze. It runs once,
  // then nothing moves until somebody asks for more.
  (() => {
    const box = $('.maze'), hero = $('.hero'), canvas = $('.maze canvas'), pen = canvas.getContext('2d');
    const lead = $('.lead'), pointer = $('.pointer'), walls = $('.walls');
    let m = maze(356), here = m.door, line, view, done = 0, frame = 0;

    const css = (name) => getComputedStyle(document.documentElement).getPropertyValue(name);
    const measure = () => {
      const w = box.clientWidth, h = box.clientHeight, z = Math.min(devicePixelRatio || 1, 2);
      const s = Math.max(w / W, h / H);
      canvas.width = w * z; canvas.height = h * z;
      pen.setTransform(z, 0, 0, z, 0, 0);
      pen.strokeStyle = css('--lit'); pen.lineWidth = parseFloat(css('--line')); pen.lineJoin = 'miter'; pen.lineCap = 'square';
      view = { s, y: (h - H * s) / 2, w, h, z };
    };
    // On whole pixels, so the pieces of the line join without a mark
    const whole = (v) => Math.round(v * view.z) / view.z;
    const screen = ([x, y]) => [whole(x * view.s), whole(y * view.s + view.y)];
    // Distances along the line, in pixels. A line that starts at the door has its lead before it.
    const prepare = (route, before) => {
      const pts = route.map(screen), at = [0];
      pts.forEach((p, i) => i && at.push(at[i - 1] + Math.hypot(p[0] - pts[i - 1][0], p[1] - pts[i - 1][1])));
      line = { route, pts, at, before, total: before + at[at.length - 1] };
    };
    const place = (n) => { // where the pointer is after n pixels
      n -= line.before;
      if (n < 0) return [n, line.pts[0][1], 0];
      let i = 1;
      while (i < line.at.length - 1 && line.at[i] < n) i++;
      const a = line.pts[i - 1], b = line.pts[i], f = Math.min(1, (n - line.at[i - 1]) / (line.at[i] - line.at[i - 1] || 1));
      return [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f, i];
    };
    const draw = (from, to) => { // only the new part
      if (line.before) lead.style.transform = `scaleX(${Math.min(1, to / line.before)})`;
      if (to <= line.before) return;
      const a = place(Math.max(from, line.before)), b = place(to);
      pen.beginPath(); pen.moveTo(a[0], a[1]);
      for (let i = Math.max(1, a[2]); i < b[2]; i++) pen.lineTo(...line.pts[i]);
      pen.lineTo(b[0], b[1]); pen.stroke();
    };
    const point = (p) => { pointer.style.transform = `translate(${p[0]}px, ${p[1]}px)`; };
    const finish = () => {
      cancelAnimationFrame(frame); frame = 0;
      pen.clearRect(0, 0, view.w, view.h); draw(0, line.total); done = line.total; point(place(done));
      if (here === m.home) { box.classList.add('arrived'); pointer.style.opacity = 0; }
    };
    const go = (to) => {
      const from = here, route = m.route(from, to);
      if (!route) return;
      cancelAnimationFrame(frame);
      measure(); box.classList.add('drawn'); hero.classList.add('on');
      prepare(route, from === m.door ? lead.offsetWidth : 0);
      here = to; done = 0;
      pointer.style.opacity = calm.matches ? 0 : 1;
      if (calm.matches) { finish(); if (to !== m.home) pointer.style.opacity = 1; return; }
      point(place(0));
      const time = Math.min(7500, 700 + line.total * 1.5), ease = (t) => t < .5 ? 2 * t * t : 1 - 2 * (1 - t) ** 2;
      let start;
      const step = (now) => {
        start ??= now;
        const t = Math.min(1, (now - start) / time), n = ease(t) * line.total;
        draw(done, n); done = n; point(place(n));
        if (t < 1) frame = requestAnimationFrame(step); else finish();
      };
      frame = requestAnimationFrame(step);
    };
    const renew = () => {
      let next, seed, n;
      do { seed = 1 + Math.floor(Math.random() * 1e6); next = maze(seed); n = next && size(next.route(next.door, next.home)); } while (!next || n < 3600 || n > 5800);
      m = next; here = m.door; walls.setAttribute('d', m.walls);
      box.classList.remove('arrived');
      go(m.home);
    };

    $('#again').addEventListener('click', renew);
    box.addEventListener('click', (e) => {
      if (e.target.closest('.maze-note')) return;
      const r = box.getBoundingClientRect(); measure();
      const x = (e.clientX - r.left) / view.s, y = (e.clientY - r.top - view.y) / view.s;
      const spot = m.spots.reduce((a, b) => { const d = (b.p[0] - x) ** 2 + (b.p[1] - y) ** 2; return d < a.d ? { d, b } : a; }, { d: Infinity }).b;
      if (frame) { finish(); }
      if (spot !== here) go(spot);
    });
    // A new size: draw the finished line again
    new ResizeObserver(() => {
      if (!line || (box.clientWidth === view.w && box.clientHeight === view.h)) return;
      const before = line.before && lead.offsetWidth;
      cancelAnimationFrame(frame); measure(); prepare(line.route, before); done = 0; finish();
    }).observe(box);
    // Out of sight, nothing runs
    new IntersectionObserver(([e]) => { if (!e.isIntersecting && frame) finish(); }).observe(box);

    if (calm.matches) here = m.home; else go(m.home);
  })();

  // ---------------------------------------------------------------- the films
  // They start by themselves, except for people who asked for less motion. Out of sight they wait.
  const film = $('#film');
  for (const v of $$('video')) {
    if (calm.matches) { v.autoplay = false; v.preload = 'none'; v.load(); continue; }
    let ours = false;
    new IntersectionObserver(([e]) => {
      if (!e.isIntersecting && !v.paused) { v.pause(); ours = true; }
      else if (e.isIntersecting && ours) { ours = false; v.play().catch(() => {}); }
    }).observe(v);
  }

  // ---------------------------------------------------------------- tabs
  // Without this script every panel is on the page, one under the other.
  $$('[data-tabs]').forEach((group) => {
    const list = document.createElement('div'), panels = $$('.panel', group);
    list.setAttribute('role', 'tablist');
    list.setAttribute('aria-label', group.dataset.tabs);
    const tabs = panels.map((panel) => {
      const tab = document.createElement('button');
      tab.type = 'button'; tab.id = panel.id + '-tab'; tab.append(...$('h3', panel).cloneNode(true).childNodes);
      tab.setAttribute('role', 'tab'); tab.setAttribute('aria-controls', panel.id);
      panel.setAttribute('role', 'tabpanel'); panel.setAttribute('aria-labelledby', tab.id);
      list.append(tab);
      return tab;
    });
    const show = (n) => tabs.forEach((tab, i) => {
      tab.setAttribute('aria-selected', String(i === n)); tab.tabIndex = i === n ? 0 : -1; panels[i].hidden = i !== n;
    });
    tabs.forEach((tab, i) => {
      tab.addEventListener('click', () => show(i));
      tab.addEventListener('keydown', (e) => {
        const n = { ArrowRight: i + 1, ArrowLeft: i - 1, Home: 0, End: tabs.length - 1 }[e.key];
        if (n === undefined) return;
        e.preventDefault();
        const to = (n + tabs.length) % tabs.length; show(to); tabs[to].focus();
      });
    });
    group.prepend(list); group.classList.add('ready');
    const system = /Win/.test(navigator.platform) ? 'windows' : /Linux/.test(navigator.platform) && !/Android/.test(navigator.userAgent) ? 'linux' : '';
    show(Math.max(0, panels.findIndex((p) => p.id === system)));
  });

  // ---------------------------------------------------------------- copy
  const said = $('#said');
  $$('[data-copy]').forEach((button) => {
    let timer;
    button.addEventListener('click', async () => {
      const pre = $('pre', button.closest('.code'));
      try {
        await navigator.clipboard.writeText(pre.textContent);
        button.textContent = said.textContent = 'Copied';
        clearTimeout(timer);
        timer = setTimeout(() => { button.textContent = 'Copy'; said.textContent = ''; }, 1600);
      } catch { // no clipboard: select the text instead
        const range = document.createRange(); range.selectNodeContents(pre);
        const selection = getSelection(); selection.removeAllRanges(); selection.addRange(range);
      }
    });
  });

  // ---------------------------------------------------------------- theme
  // The system decides until somebody presses the button
  const page = document.documentElement, toggle = $('#theme-toggle'), night = matchMedia('(prefers-color-scheme: dark)');
  const dark = () => (page.dataset.theme || (night.matches ? 'dark' : 'light')) === 'dark';
  const label = () => toggle.setAttribute('aria-label', dark() ? 'Switch to light theme' : 'Switch to dark theme');
  // The film goes on in the page's colors. (index.html has picked the first one by the system's.)
  const recolor = (first) => {
    const file = `assets/desktop-${dark() ? 'dark' : 'light'}`, at = film.currentTime;
    film.poster = file + '.jpg';
    if (first ? dark() === night.matches : film.currentSrc.endsWith(file + '.mp4')) return;
    if (at) film.autoplay = !film.paused;
    film.src = file + '.mp4'; film.currentTime = at;
  };
  label(); recolor(true);
  night.addEventListener('change', () => { label(); recolor(); });
  toggle.addEventListener('click', () => {
    page.dataset.theme = dark() ? 'light' : 'dark';
    try { localStorage.setItem('deskmage-theme', page.dataset.theme); } catch {}
    label(); recolor();
  });
})();
