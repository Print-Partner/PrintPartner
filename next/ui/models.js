// Original millimetre fixtures. Each counterbore and perimeter is part of
// the same triangulated solid used by the STL writer and the bench renderer.
const example = [
  ['Gantry corner', 4, '#ef5926', ['11', '1.']],
  ['Motor mount', 2, '#47516b', ['111', '131', '111']],
  ['Belt tensioner', 4, '#ef5926', ['121']],
  ['Idler spacer', 6, '#92add8', ['2']],
  ['Rail joiner', 4, '#47516b', ['11', '11']],
  ['Cable saddle', 4, '#92add8', ['11']],
]
function fixture(pattern) {
  const verts = []
  const tri = (a, b, c) => verts.push(...a, ...b, ...c)
  const side = (a, b, c, d) => {
    tri(a, b, c)
    tri(a, c, d)
  }
  const has = (x, y) => Number(pattern[y]?.[x]) > 0
  const N = 48,
    span = 8
  for (let y = 0; y < pattern.length; y++)
    for (let x = 0; x < pattern[y].length; x++) {
      if (!has(x, y)) continue
      const style = Number(pattern[y][x]),
        h = style === 2 && pattern[0].length === 1 ? 14 : 9
      const rings = [[], [], [], [], [], [], []]
      for (let i = 0; i < N; i++) {
        const a = (2 * Math.PI * i) / N,
          c = Math.cos(a),
          s = Math.sin(a)
        const circular = pattern[0].length === 1
        const outer = circular ? span : span / Math.max(Math.abs(c), Math.abs(s))
        const r = [0, 2.1, 3.9, 6.3][style],
          lip = r + (style === 3 ? 0.6 : 1.9)
        let k = 0
        for (const [radius, z] of [
          [outer, 0],
          [outer, h],
          [lip + 0.45, h],
          [lip, h - 0.45],
          [lip, h - 3],
          [r, h - 3],
          [r, 0],
        ]) {
          const clean = (v) => Math.round(v * 10000) / 10000
          rings[k++].push([clean(x * 16 + c * radius), clean(y * 16 + s * radius), z])
        }
      }
      for (let i = 0; i < N; i++) {
        const j = (i + 1) % N,
          dir = Math.floor((i + N / 8) / (N / 4)) % 4
        for (let k = 0; k < 7; k++) {
          if (k === 0 && has(x + [1, 0, -1, 0][dir], y + [0, 1, 0, -1][dir])) continue
          const a = rings[k],
            b = rings[(k + 1) % 7]
          side(a[i], a[j], b[j], b[i])
        }
      }
    }
  return new Float32Array(verts)
}

function normal(v, i) {
  const a = v[i + 3] - v[i],
    b = v[i + 4] - v[i + 1],
    c = v[i + 5] - v[i + 2]
  const x = v[i + 6] - v[i],
    y = v[i + 7] - v[i + 1],
    z = v[i + 8] - v[i + 2]
  const nx = b * z - c * y,
    ny = c * x - a * z,
    nz = a * y - b * x
  const length = Math.hypot(nx, ny, nz)
  if (!Number.isFinite(length) || length === 0) return null
  return [nx / length, ny / length, nz / length]
}
function binarySTL(vertices) {
  const data = new Uint8Array(84 + (vertices.length / 9) * 50)
  const view = new DataView(data.buffer)
  view.setUint32(80, vertices.length / 9, true)
  let off = 84
  for (let i = 0; i < vertices.length; i += 9) {
    for (const value of [...normal(vertices, i), ...vertices.subarray(i, i + 9)]) {
      view.setFloat32(off, value, true)
      off += 4
    }
    off += 2
  }
  return data
}
function readSTL(data) {
  const invalid = () => {
    throw Error('Choose a complete binary or ASCII STL with 1 to 2,000,000 valid triangles.')
  }
  if (!(data instanceof Uint8Array) || data.length > 268435456 || data.length < 50) invalid()
  const input = new DataView(data.buffer, data.byteOffset, data.byteLength)
  const n = data.length >= 84 ? input.getUint32(80, true) : 0
  let v
  if (n > 0 && n <= 2000000 && data.length === 84 + 50 * n) {
    v = new Float32Array(n * 9)
    for (let t = 0; t < n; t++)
      for (let j = 0; j < 9; j++) v[9 * t + j] = input.getFloat32(96 + t * 50 + j * 4, true)
  } else {
    const text = new TextDecoder('utf-8', { fatal: true }).decode(data).trim()
    if (!/^solid\b/i.test(text) || !/(?:^|\n)\s*endsolid\b[^\n]*$/i.test(text)) invalid()
    const coords = [],
      tokens = text.split(/\r?\n/).slice(1, -1).join(' ').trim().split(/\s+/)
    let pos = 0
    function match(word) {
      if (tokens[pos++]?.toLowerCase() !== word) invalid()
    }
    function vector() {
      for (let j = 0; j < 3; j++) {
        const t = tokens[pos++]
        if (!/^[+-]?(?:\d+\.?\d*|\.\d+)(?:e[+-]?\d+)?$/i.test(t) || !Number.isFinite(+t)) invalid()
        coords.push(+t)
      }
    }
    while (pos < tokens.length) {
      match('facet')
      match('normal')
      vector()
      coords.length -= 3
      match('outer')
      match('loop')
      for (let j = 0; j < 3; j++) {
        match('vertex')
        vector()
      }
      match('endloop')
      match('endfacet')
      if (coords.length > 18000000) invalid()
    }
    if (!coords.length) invalid()
    v = new Float32Array(coords)
  }
  for (const x of v) if (!Number.isFinite(x) || Math.abs(x) > 1e6) invalid()
  for (let i = 0; i < v.length; i += 9) if (!normal(v, i)) invalid()
  return v
}

// Orthographic projection with a depth buffer. Cache only the rendered views,
// so inspecting a batch never needs to rasterize the whole library.
function drawPart(canvas, v, hex, angle = -0.68, regions = []) {
  const w = canvas.width,
    h = canvas.height,
    ctx = canvas.getContext('2d')
  const image = ctx.createImageData(w, h),
    pixels = image.data,
    zbuf = new Float32Array(w * h).fill(-Infinity)
  const a = Math.cos(angle),
    b = Math.sin(angle),
    c = 0.6,
    s = 0.8
  const points = new Float64Array(v.length)
  let left = Infinity,
    right = -Infinity,
    top = Infinity,
    bottom = -Infinity
  for (let i = 0; i < v.length; i += 3) {
    const x = v[i] * a - v[i + 1] * b,
      depth = v[i] * b + v[i + 1] * a
    const y = depth * c - v[i + 2] * s
    points[i] = x
    points[i + 1] = y
    points[i + 2] = depth * s + v[i + 2] * c
    left = Math.min(x, left)
    right = Math.max(x, right)
    top = Math.min(top, y)
    bottom = Math.max(bottom, y)
  }
  const scale = 0.93 * Math.min(w / Math.max(1e-9, right - left), h / Math.max(1e-9, bottom - top))
  for (let i = 0; i < v.length; i += 3) {
    points[i] = (points[i] - (left + right) / 2) * scale + w / 2
    points[i + 1] = (points[i + 1] - (top + bottom) / 2) * scale + h / 2
    points[i + 2] *= scale
  }
  const channels = (color) =>
    color
      .slice(1)
      .match(/../g)
      .map((t) => parseInt(t, 16))
  let rgb = channels(hex),
    next = 0
  for (let i = 0; i < v.length; i += 9) {
    if (i === regions[next]?.offset) rgb = channels(regions[next++].color)
    const [x, y, z, x1, y1, z1, x2, y2, z2] = points.subarray(i, i + 9)
    const dx = x1 - x,
      dy = y1 - y,
      ex = x2 - x,
      ey = y2 - y,
      det = dx * ey - ex * dy
    if (Math.abs(det) < 1e-10) continue
    const n = normal(v, i)
    if (!n) continue
    const [nx, ny, nz] = n,
      r = nx * a - ny * b,
      q = nx * b + ny * a
    const light = Math.max(0, -r * 0.55 + q * 0.33 + nz * 0.86)
    const gloss = Math.max(0, -r * 0.4 + q * 0.72 + nz * 0.56) ** 12 * 43
    const xmin = Math.max(0, Math.floor(Math.min(x, x1, x2))),
      xmax = Math.min(w - 1, Math.ceil(Math.max(x, x1, x2)))
    const ymin = Math.max(0, Math.floor(Math.min(y, y1, y2))),
      ymax = Math.min(h - 1, Math.ceil(Math.max(y, y1, y2)))
    for (let yy = ymin; yy <= ymax; yy++)
      for (let xx = xmin; xx <= xmax; xx++) {
        const u = ((xx - x) * ey - (yy - y) * ex) / det,
          t = ((yy - y) * dx - (xx - x) * dy) / det
        if (u < -1e-7 || t < -1e-7 || u + t > 1.0000001) continue
        const index = yy * w + xx,
          d = z + (z1 - z) * u + (z2 - z) * t
        if (d <= zbuf[index]) continue
        zbuf[index] = d
        const layers = 1 + 0.028 * Math.sin(nz > 0.9 ? (xx + yy * 0.48) * 1.6 : (d * c - yy * s) * 2.12)
        for (let ch = 0; ch < 3; ch++)
          pixels[index * 4 + ch] = rgb[ch] * (0.46 + 0.77 * light) * layers + gloss + 7 + (4 * xx) / w
        pixels[index * 4 + 3] = 255
      }
  }
  // A light contact shadow where a surface sits behind its neighbour.
  for (let i = 0; i < zbuf.length; i++) {
    if (zbuf[i] === -Infinity) continue
    let factor = 1
    for (const d of [2, 6, 12]) {
      if (zbuf[i - d] > zbuf[i] + d * 1.4) factor *= 0.88
      if (zbuf[i - d * w] > zbuf[i] + d * 1.4) factor *= 0.88
    }
    for (let j = 0; j < 3; j++) pixels[4 * i + j] *= factor
  }
  ctx.putImageData(image, 0, 0)
}
