let ml = null;
let map = null;
let root = null;
let pick = null;
let base = "";
let globe = false;
let latest = null;
let ready = false;
const marks = { cell: new Map(), face: new Map(), site: new Map(), server: new Map() };

function css(name, fallback) {
  const v = getComputedStyle(document.documentElement).getPropertyValue(name).trim();
  return v || fallback;
}

function empty() {
  return { type: "FeatureCollection", features: [] };
}

function arc(a, b, n) {
  const r = Math.PI / 180;
  const lon1 = a[0] * r, lat1 = a[1] * r, lon2 = b[0] * r, lat2 = b[1] * r;
  const h = Math.sin((lat2 - lat1) / 2) ** 2 + Math.cos(lat1) * Math.cos(lat2) * Math.sin((lon2 - lon1) / 2) ** 2;
  const d = 2 * Math.asin(Math.min(1, Math.sqrt(h)));
  if (d < 1e-9) return [a, b];
  const pts = [];
  for (let i = 0; i <= n; i++) {
    const f = i / n;
    const A = Math.sin((1 - f) * d) / Math.sin(d);
    const B = Math.sin(f * d) / Math.sin(d);
    const x = A * Math.cos(lat1) * Math.cos(lon1) + B * Math.cos(lat2) * Math.cos(lon2);
    const y = A * Math.cos(lat1) * Math.sin(lon1) + B * Math.cos(lat2) * Math.sin(lon2);
    const z = A * Math.sin(lat1) + B * Math.sin(lat2);
    pts.push([Math.atan2(y, x) / r, Math.atan2(z, Math.sqrt(x * x + y * y)) / r]);
  }
  for (let i = 1; i < pts.length; i++) {
    while (pts[i][0] - pts[i - 1][0] > 180) pts[i][0] -= 360;
    while (pts[i][0] - pts[i - 1][0] < -180) pts[i][0] += 360;
  }
  return pts;
}

function colors() {
  return {
    water: css("--map-water", "#0d1014"),
    land: css("--map-land", "#1b2028"),
    coast: css("--map-coast", "#2b323d"),
    border: css("--map-border", "#2b323d"),
    face: css("--map-face", "#6b7a90"),
    lost: css("--outage", "#ff6b6b"),
    link: css("--map-link", "#8796ab"),
    guard: css("--guard", "#2bb5c9"),
  };
}

function style() {
  const c = colors();
  return {
    version: 8,
    projection: { type: globe ? "globe" : "mercator" },
    sources: {
      land: { type: "geojson", data: base + "vendor/natural-earth/ne_110m_land.geojson" },
      borders: { type: "geojson", data: base + "vendor/natural-earth/ne_110m_admin_0_boundary_lines_land.geojson" },
      faces: { type: "geojson", data: empty() },
      guards: { type: "geojson", data: empty() },
      links: { type: "geojson", data: empty() },
    },
    layers: [
      { id: "water", type: "background", paint: { "background-color": c.water } },
      { id: "land", type: "fill", source: "land", paint: { "fill-color": c.land } },
      { id: "coast", type: "line", source: "land", paint: { "line-color": c.coast, "line-width": 0.6 } },
      { id: "borders", type: "line", source: "borders", paint: { "line-color": c.border, "line-width": 0.6, "line-dasharray": [3, 2] } },
      { id: "links", type: "line", source: "links", minzoom: 6.5, layout: { "line-cap": "round" }, paint: { "line-color": c.link, "line-width": 1.4, "line-opacity": 0.7 } },
      { id: "faces", type: "line", source: "faces", filter: ["!", ["get", "lost"]], layout: { "line-cap": "round", "line-join": "round" }, paint: { "line-color": c.face, "line-width": ["interpolate", ["linear"], ["zoom"], 1, 1.1, 6, 2.4], "line-opacity": 0.7 } },
      { id: "faces-lost", type: "line", source: "faces", filter: ["get", "lost"], layout: { "line-cap": "round" }, paint: { "line-color": c.lost, "line-width": 1.4, "line-dasharray": [1.5, 2.5], "line-opacity": 0.85 } },
      { id: "guards", type: "line", source: "guards", layout: { "line-cap": "round" }, paint: { "line-color": c.guard, "line-width": 2, "line-dasharray": [2, 2], "line-opacity": 0.9 } },
    ],
  };
}

function zoomClass() {
  if (!map || !root) return;
  const z = map.getZoom();
  root.dataset.z = z < 2.6 ? "far" : z < 6.5 ? "mid" : "near";
}

export async function map_init(id, onSelect) {
  pick = onSelect;
  base = new URL(".", document.baseURI).href;
  if (!ml) {
    ml = await import(base + "vendor/maplibre-gl/maplibre-gl.js");
    ml.setWorkerUrl(base + "vendor/maplibre-gl/maplibre-gl-worker.js");
  }
  root = document.getElementById(id);
  if (!root) return false;
  map = new ml.Map({
    container: root,
    style: style(),
    center: [12, 28],
    zoom: 1.5,
    minZoom: root.clientWidth < 700 ? -0.6 : 0.6,
    maxZoom: 13,
    attributionControl: false,
    dragRotate: false,
    pitchWithRotate: false,
    touchPitch: false,
    fadeDuration: 0,
  });
  map.touchZoomRotate.disableRotation();
  map.keyboard.disableRotation();
  map.on("zoom", zoomClass);
  await new Promise((resolve) => map.once("load", resolve));
  ready = true;
  zoomClass();
  map_theme();
  if (latest) apply(latest);
  return true;
}

function sync(kind, items, make, update) {
  const m = marks[kind];
  const seen = new Set();
  for (const it of items) {
    seen.add(it.key);
    let rec = m.get(it.key);
    const off = it.offset || [0, 0];
    if (!rec) {
      const inner = make(it);
      const el = document.createElement("div");
      el.className = "mk mk-" + kind + "-wrap";
      el.appendChild(inner);
      const mk = new ml.Marker({ element: el, anchor: it.anchor || "center", offset: off }).setLngLat(it.pos).addTo(map);
      rec = { el, inner, mk, pos: it.pos.join(","), off: off.join(",") };
      m.set(it.key, rec);
    } else {
      const p = it.pos.join(",");
      if (p !== rec.pos) {
        rec.mk.setLngLat(it.pos);
        rec.pos = p;
      }
      const o = off.join(",");
      if (o !== rec.off) {
        rec.mk.setOffset(off);
        rec.off = o;
      }
    }
    update(rec.inner, it);
  }
  for (const [k, rec] of m) {
    if (!seen.has(k)) {
      rec.mk.remove();
      m.delete(k);
    }
  }
}

function hexSvg() {
  return '<svg viewBox="0 0 40 44" aria-hidden="true" focusable="false"><path class="hex-ring" d="M20 1.5 L38 11.75 L38 32.25 L20 42.5 L2 32.25 L2 11.75 Z"/><path class="hex" d="M20 6 L34 14 L34 30 L20 38 L6 30 L6 14 Z"/></svg>';
}

function makeCell(it) {
  const el = document.createElement("button");
  el.type = "button";
  el.innerHTML = '<span class="mk-hexwrap">' + hexSvg() + '<span class="mk-glyph" aria-hidden="true"></span></span><span class="mk-label" aria-hidden="true"><span class="mk-name"></span><span class="mk-sub"></span></span>';
  el.addEventListener("click", (e) => {
    e.stopPropagation();
    if (pick) pick("cell", el.dataset.id);
  });
  return el;
}

function setText(el, sel, text) {
  const n = el.querySelector(sel);
  if (n && n.textContent !== text) n.textContent = text;
}

function updateCell(el, c) {
  el.dataset.id = c.id;
  const cls = ["mk-cell", "s-" + c.status];
  if (c.selected) cls.push("is-selected");
  if (!c.reachable) cls.push("is-lost");
  if (c.quarantined) cls.push("is-quarantined");
  if (c.served_by) cls.push("is-served");
  if (c.pick) cls.push("pick-" + c.pick);
  const name = cls.join(" ");
  if (el.className !== name) el.className = name;
  el.setAttribute("aria-label", c.aria);
  el.setAttribute("aria-pressed", c.selected ? "true" : "false");
  setText(el, ".mk-name", c.name);
  setText(el, ".mk-sub", c.sub);
  setText(el, ".mk-glyph", c.glyph);
}

function makeFace() {
  const el = document.createElement("span");
  el.setAttribute("aria-hidden", "true");
  return el;
}

function updateFace(el, f) {
  const name = "mk-face" + (f.lost ? " is-lost" : "") + (f.hot ? " is-hot" : "");
  if (el.className !== name) el.className = name;
  if (el.textContent !== f.label) el.textContent = f.label;
}

function makeSite(it) {
  const el = document.createElement("button");
  el.type = "button";
  el.innerHTML = '<span class="mk-sq" aria-hidden="true"></span><span class="mk-site-label" aria-hidden="true"></span>';
  el.addEventListener("click", (e) => {
    e.stopPropagation();
    if (pick) pick("site", el.dataset.id);
  });
  return el;
}

function updateSite(el, s) {
  el.dataset.id = s.id;
  const name = "mk-site" + (s.down ? " is-down" : "");
  if (el.className !== name) el.className = name;
  el.setAttribute("aria-label", s.aria);
  setText(el, ".mk-site-label", s.label);
}

function makeServer() {
  const el = document.createElement("button");
  el.type = "button";
  el.addEventListener("click", (e) => {
    e.stopPropagation();
    if (pick) pick("server", el.dataset.id);
  });
  return el;
}

function updateServer(el, s) {
  el.dataset.id = s.id;
  const name = "mk-server st-" + s.state + (s.selected ? " is-selected" : "") + (s.voter ? " is-voter" : "");
  if (el.className !== name) el.className = name;
  el.setAttribute("aria-label", s.aria);
  el.setAttribute("aria-pressed", s.selected ? "true" : "false");
  el.title = s.id;
}

function lines(list, closeArc) {
  return {
    type: "FeatureCollection",
    features: list.map((l) => ({ type: "Feature", properties: { lost: !!l.lost, mode: l.mode || "" }, geometry: { type: "LineString", coordinates: closeArc ? arc(l.a, l.b, 48) : [l.a, l.b] } })),
  };
}

function apply(d) {
  if (!map || !ready) return;
  const faces = d.faces || [];
  map.getSource("faces").setData(lines(faces, true));
  map.getSource("guards").setData(lines(d.guards || [], true));
  map.getSource("links").setData(lines(d.links || [], false));
  sync("cell", (d.cells || []).map((c) => ({ ...c, key: c.id, pos: [c.lon, c.lat] })), makeCell, updateCell);
  sync(
    "face",
    faces.map((f) => {
      const pts = arc(f.a, f.b, 48);
      return { ...f, key: f.key, pos: pts[Math.floor(pts.length / 2)] };
    }),
    makeFace,
    updateFace,
  );
  sync("site", (d.sites || []).map((s) => ({ ...s, key: s.id, pos: [s.lon, s.lat] })), makeSite, updateSite);
  sync("server", (d.servers || []).map((s) => ({ ...s, key: s.id, pos: [s.lon, s.lat], offset: [s.ox, s.oy] })), makeServer, updateServer);
}

export function map_set_data(json) {
  try {
    latest = JSON.parse(json);
  } catch (e) {
    return;
  }
  if (map && ready) apply(latest);
}

export function map_theme() {
  if (!map || !ready) return;
  const c = colors();
  map.setPaintProperty("water", "background-color", c.water);
  map.setPaintProperty("land", "fill-color", c.land);
  map.setPaintProperty("coast", "line-color", c.coast);
  map.setPaintProperty("borders", "line-color", c.border);
  map.setPaintProperty("faces", "line-color", c.face);
  map.setPaintProperty("faces-lost", "line-color", c.lost);
  map.setPaintProperty("links", "line-color", c.link);
  map.setPaintProperty("guards", "line-color", c.guard);
}

export function map_projection(on) {
  globe = !!on;
  if (map && ready && map.setProjection) map.setProjection({ type: globe ? "globe" : "mercator" });
}

function reduced() {
  return window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)").matches;
}

export function map_frame(west, south, east, north, right, bottom, maxZoom) {
  if (!map) return;
  const w = root ? root.clientWidth : 1000;
  const h = root ? root.clientHeight : 800;
  const phone = w < 700;
  const side = phone ? 30 : 80;
  const pad = { top: phone ? 40 : 90, left: side, right: right + side, bottom: bottom + (phone ? 24 : side) };
  const spare = h - pad.top - pad.bottom;
  if (spare < 90) pad.top = Math.max(8, pad.top - (90 - spare));
  const b = new ml.LngLatBounds([west, south], [east, north]);
  map.fitBounds(b, { padding: pad, maxZoom: phone ? maxZoom - 1 : maxZoom, linear: false, duration: reduced() ? 0 : 1100 });
}

export function map_fit(right, bottom) {
  if (!map || !latest || !latest.cells || latest.cells.length === 0) return;
  const b = new ml.LngLatBounds();
  for (const c of latest.cells) b.extend([c.lon, c.lat]);
  const w = root ? root.clientWidth : 1000;
  const phone = w < 700;
  const pad = phone ? { top: 120, left: 20, right: right + 96, bottom: bottom + 60 } : { top: 90, left: 70, right: right + 190, bottom: bottom + 70 };
  map.fitBounds(b, { padding: pad, maxZoom: 4, duration: reduced() ? 0 : 900 });
}

export function map_zoom(delta) {
  if (!map) return;
  if (delta > 0) map.zoomIn({ duration: reduced() ? 0 : 250 });
  else map.zoomOut({ duration: reduced() ? 0 : 250 });
}

export function map_resize() {
  if (map) map.resize();
}

export function map_destroy() {
  for (const k of Object.keys(marks)) {
    for (const rec of marks[k].values()) rec.mk.remove();
    marks[k].clear();
  }
  if (map) map.remove();
  map = null;
  root = null;
  ready = false;
}
