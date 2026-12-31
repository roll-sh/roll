/**
 * A small renderer for things screwed to the page's wall (page.tsx). World units are CSS pixels of
 * the first screen: x right, y down, z out of the wall toward the visitor. The wall itself is the
 * page's own ground. This canvas lies over it and draws the objects, the shadows they throw on it and,
 * where the ground is black, the lamp's light on the plaster: a shadow has to fall on something.
 */
export type V3 = [number, number, number];

/** A ring's outline: where it is at an angle. */
type Outline = (angle: number) => [number, number];
interface Mesh {
  pos: number[];
  nor: number[];
  idx: number[];
}
interface Uploaded {
  vao: WebGLVertexArrayObject;
  count: number;
  pos: WebGLBuffer;
  nor: WebGLBuffer;
  idx: WebGLBuffer;
}

const TAU = Math.PI * 2;
const SEG = 72;

// A loft: rings of points, each ring a closed outline at a height. Normals come from its neighbours.
const round = (r: number): Outline => (a) => [Math.cos(a) * r, Math.sin(a) * r];
const box = (w: number, h: number, n = 5): Outline => (a) => {
  const c = Math.cos(a);
  const s = Math.sin(a);
  const k = Math.pow(Math.pow(Math.abs(c), n) + Math.pow(Math.abs(s), n), -1 / n);
  return [c * k * w, s * k * h];
};
function loft(rings: [Outline, number][], seg = SEG): Mesh {
  const pos: number[] = [];
  const nor: number[] = [];
  const idx: number[] = [];
  const P = rings.map(([f, z]) => Array.from({ length: seg }, (_, i): V3 => {
    const [x, y] = f((i / seg) * TAU);
    return [x, y, z];
  }));
  const sub = (a: V3, b: V3): V3 => [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
  const face = (j: number, i: number): V3 => {
    const u = sub(P[j + 1][(i + 1) % seg], P[j][i]);
    const v = sub(P[j + 1][i], P[j][(i + 1) % seg]);
    return [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]];
  };
  const F = P.slice(0, -1).map((_, j) => Array.from({ length: seg }, (_, i) => face(j, i)));
  // Every band has its own vertices, so an edge between two bands is as sharp as the turn between
  // them: under 40 degrees it's smoothed, over that it's an edge.
  const norm = (v: V3): V3 => {
    const l = Math.hypot(...v) || 1;
    return [v[0] / l, v[1] / l, v[2] / l];
  };
  const plus = (a: V3, b: V3): V3 => [a[0] + b[0], a[1] + b[1], a[2] + b[2]];
  const at = (j: number, i: number, side: number): V3 => {
    const l = (i + seg - 1) % seg;
    const mine = norm(plus(F[j][i], F[j][l]));
    const o = F[j + side];
    if (!o) return mine;
    const other = norm(plus(o[i], o[l]));
    const dot = mine[0] * other[0] + mine[1] * other[1] + mine[2] * other[2];
    return dot > 0.76 ? norm(plus(mine, other)) : mine;
  };
  for (let j = 0; j < F.length; j++) {
    const base = pos.length / 3;
    for (let i = 0; i < seg; i++) {
      pos.push(...P[j][i]);
      nor.push(...at(j, i, -1));
    }
    for (let i = 0; i < seg; i++) {
      pos.push(...P[j + 1][i]);
      nor.push(...at(j, i, 1));
    }
    for (let i = 0; i < seg; i++) {
      const n = (i + 1) % seg;
      idx.push(base + i, base + n, base + seg + i, base + n, base + seg + n, base + seg + i);
    }
  }
  return { pos, nor, idx };
}
const moved = (m: Mesh, x: number, y: number, z: number): Mesh => ({ ...m, pos: m.pos.map((v, i) => v + [x, y, z][i % 3]) });
function join(...ms: Mesh[]): Mesh {
  const out: Mesh = { pos: [], nor: [], idx: [] };
  for (const m of ms) {
    const b = out.pos.length / 3;
    for (const v of m.pos) out.pos.push(v);
    for (const v of m.nor) out.nor.push(v);
    for (const v of m.idx) out.idx.push(v + b);
  }
  return out;
}

// Sizes are in units; a unit is scaled to pixels by the scene. A plug's body is 2.6 across, its
// pins 1.3 long and 1.32 apart, as the real one's 37, 18.5 and 19 mm.
const WELL = 1.36;
export const DEEP = 0.86;
const MESH = {
  plate: () => loft([
    [box(2.12, 2.12, 9), 0], [box(2.12, 2.12, 9), 0.13], [box(2.08, 2.08, 9), 0.19], [box(2.01, 2.01, 9), 0.22],
    [round(WELL + 0.2), 0.22], [round(WELL + 0.17), 0.26], [round(WELL + 0.05), 0.26], [round(WELL), 0.21],
    [round(WELL - 0.03), -DEEP], [round(0.001), -DEEP],
  ], 96),
  holes: () => join(...[-0.66, 0.66].map((x) => moved(loft([[round(0.21), 0], [round(0.001), 0]], 28), x, 0, -DEEP + 0.012))),
  clips: () => join(...[-1, 1].map((s) => moved(loft([[box(0.17, 0.1), 0], [box(0.17, 0.1), 0.66], [box(0.12, 0.06), 0.72], [box(0.001, 0.001), 0.72]], 24), 0, s * (WELL - 0.12), -DEEP))),
  body: () => {
    const g = (w: number, h: number) => box(w, h, 3.1);
    const rings: [Outline, number][] = [
      [round(0.001), 0], [round(1.2), 0], [round(1.27), 0.05], [round(1.27), 1.02],
      [round(1.45), 1.09], [round(1.49), 1.15], [round(1.49), 1.36], [round(1.44), 1.43], [round(1.3), 1.47],
      [g(1.16, 0.98), 1.56],
    ];
    for (let i = 0; i < 5; i++) {
      const z = 1.74 + i * 0.2;
      const w = 1.13 - i * 0.045;
      const h = 0.93 - i * 0.05;
      rings.push([g(w, h), z], [g(w - 0.055, h - 0.055), z + 0.04], [g(w - 0.055, h - 0.055), z + 0.1], [g(w - 0.01, h - 0.01), z + 0.14]);
    }
    rings.push([g(0.9, 0.7), 2.8], [g(0.82, 0.62), 2.95], [g(0.66, 0.5), 3.03], [round(0.36), 3.05]);
    for (let i = 0; i < 6; i++) {
      const z = 3.1 + i * 0.17;
      const r = 0.34 - i * 0.022;
      rings.push([round(r), z], [round(r), z + 0.08], [round(r - 0.07), z + 0.1], [round(r - 0.07), z + 0.15]);
    }
    rings.push([round(0.17), 4.14], [round(0.001), 4.14]);
    return loft(rings, 80);
  },
  pins: () => join(...[-0.66, 0.66].map((x) => moved(loft([
    [round(0.17), 0.02], [round(0.17), -1.18], [round(0.145), -1.26], [round(0.08), -1.31], [round(0.001), -1.32],
  ], 28), x, 0, 0))),
  bell: () => loft([
    [box(1.02, 1.02, 7), 0], [box(1.02, 1.02, 7), 0.11], [box(0.99, 0.99, 7), 0.16], [box(0.94, 0.94, 7), 0.18],
    [round(0.7), 0.18], [round(0.68), 0.21], [round(0.64), 0.21], [round(0.62), 0.17], [round(0.61), -0.1], [round(0.001), -0.1],
  ]),
  cap: () => loft([[round(0.585), -0.1], [round(0.585), 0.36], [round(0.555), 0.42], [round(0.5), 0.445], [round(0.3), 0.42], [round(0.001), 0.41]]),
};
/** Where the cable leaves the plug. */
export const BACK = 4.1;

const VERT = `#version 300 es
precision highp float;
layout(location=0) in vec3 aP; layout(location=1) in vec3 aN;
uniform mat3 uR; uniform vec3 uT; uniform float uS; uniform vec2 uSize; uniform vec3 uCam; uniform float uU;
uniform bool uShadowPass; uniform vec3 uL;
out vec3 vP; out vec3 vN;
void main(){
  vec3 p = uR*(aP*uS)+uT; vP=p; vN=uR*aN;
  if(uShadowPass){
    vec2 q = p.xy - uL.xy/uL.z*p.z;
    gl_Position = vec4(q/uSize*2.-1., 1.-2.*(p.z+1.3*uU)/(9.*uU), 1.);
  } else {
    float d = uCam.z-p.z, w = d/uCam.z, n=.06*uCam.z, f=1.4*uCam.z;
    vec2 s = uCam.xy*w + (p.xy-uCam.xy);
    gl_Position = vec4(s.x/uSize.x*2.-w, w-s.y/uSize.y*2., ((f+n)*d-2.*f*n)/(f-n)/uCam.z, w);
  }
}`;
const FRAG = `#version 300 es
precision highp float; precision highp sampler2D;
in vec3 vP; in vec3 vN; out vec4 o;
uniform bool uShadowPass, uWall; uniform sampler2D uMap; uniform vec2 uSize; uniform vec3 uCam, uL, uCol, uBounce; uniform vec4 uClear; uniform float uU, uRough, uMetal, uPower, uNight, uPlaster, uShade;
float hash(vec2 p){ return fract(52.9829189*fract(dot(p,vec2(.06711056,.00583715)))); }
float shade(vec3 p, float bias){
  vec2 q = p.xy - uL.xy/uL.z*p.z; float z = (p.z+1.3*uU)/(9.*uU);
  float r0 = hash(gl_FragCoord.xy)*6.2831;
  float sum=0., n=0.;
  for(int i=0;i<12;i++){ float a=float(i)*2.39996+r0, r=sqrt((float(i)+.5)/12.)*uU*.42;
    float b=1.-texture(uMap,(q+vec2(cos(a),sin(a))*r)/uSize).r; if(b>z+bias){sum+=b;n++;} }
  if(n<.5) return 0.;
  float w = clamp((sum/n-z)*9.*.17,.02,.6)*uU;
  float hit=0.;
  for(int i=0;i<32;i++){ float a=float(i)*2.39996+r0, r=sqrt((float(i)+.5)/32.)*w;
    float b=1.-texture(uMap,(q+vec2(cos(a),sin(a))*r)/uSize).r; hit+=step(z+bias,b); }
  return hit/32.;
}
void main(){
  if(uShadowPass){ o=vec4(1); return; }
  if(uWall){
    float s = shade(vP,.012);
    // No shadow over the headline: it fades out on the way there.
    vec2 e = max(uClear.xy-vP.xy, vP.xy-uClear.zw); s *= smoothstep(0.,uU*.8,max(e.x,e.y));
    // Nor over the site's bar.
    s *= smoothstep(48.,150.,vP.y);
    // The lamp's light, gone before the wall's edges, so the wall ends in the page's own black.
    float far = distance(vP.xy*vec2(1.,1.15), vec2(uSize.x*.7,uSize.y*.4))/(min(uSize.x,uSize.y*1.6)*.62);
    float lamp = pow(1.-smoothstep(0.,1.,far),1.4)*(1.-smoothstep(.72,1.,vP.y/uSize.y));
    float grain = (hash(gl_FragCoord.xy)-.5)/255.*1.6;
    float lit = max(0., uPlaster*lamp*(1.-s*.9)+grain*step(.004,uPlaster*lamp));
    o = vec4(vec3(lit),s*uShade)*uPower; return;
  }
  vec3 N=normalize(vN), V=normalize(uCam-vP); if(dot(N,V)<0.) N=-N;
  vec3 L=uL, H=normalize(L+V); float nl=max(dot(N,L),0.), nh=max(dot(N,H),0.), nv=max(dot(N,V),.02);
  float s = shade(vP+N*uU*.02,.008);
  float a=uRough*uRough, d=a*a/(3.1416*pow(nh*nh*(a*a-1.)+1.,2.));
  vec3 F0=mix(vec3(.04),uCol,uMetal); vec3 F=F0+(1.-F0)*pow(1.-nv,5.)*(1.-uRough*.7);
  // The room: a tall window up and to the right, a pale ceiling, and the wall behind.
  vec3 R=reflect(-V,N);
  float win = smoothstep(.1,.22+uRough*.3,R.x*.8-R.y*.25)*smoothstep(.0,.25+uRough*.3,R.z-.12)*smoothstep(1.02,.8-uRough*.2,R.x);
  vec3 env = mix(uBounce*.55, vec3(.2), smoothstep(-.25,.35,R.z)) + win*1.5*vec3(1.) + max(-R.y,0.)*.22;
  vec3 amb = mix(uBounce*.62, vec3(.40), smoothstep(-.5,.6,N.z)) + max(-N.y,0.)*.16;
  float occ = 1.-s*.55;
  vec3 lit = uCol*(1.-uMetal)*(nl*(1.-s)*1.75+amb*occ) + F*env*(.55+.45*occ) + F*d*nl*(1.-s)*1.3;
  // No power: a little cold light from the left, enough to find it.
  float rim = pow(1.-nv,2.2)*max(0.,-N.x*.6-N.y*.8+.25);
  vec3 night = (uCol*.05*(max(dot(N,normalize(vec3(-.6,-.6,.55))),0.)) + rim*.055 + F*win*.018)*vec3(.86,.93,1.);
  vec3 c = lit*uPower + night*uNight*(1.-uPower);
  c = c*(1.+c*.12)/(1.+c*.72);
  o = vec4(pow(c,vec3(1./2.2)),1.);
}`;


const MAT = {
  plate: { col: [0.83, 0.82, 0.8], rough: 0.42, metal: 0, night: 0.12, white: true },
  holes: { col: [0.004, 0.004, 0.004], rough: 1, metal: 0, night: 0 },
  metal: { col: [0.78, 0.77, 0.74], rough: 0.22, metal: 1, night: 1.1 },
  plug: { col: [0.0065, 0.0065, 0.0075], rough: 0.4, metal: 0, night: 2.6 },
  cable: { col: [0.0075, 0.0075, 0.0085], rough: 0.5, metal: 0, night: 1.8 },
  bell: { col: [0.83, 0.82, 0.8], rough: 0.42, metal: 0, night: 0.035, white: true },
  cap: { col: [0.0075, 0.0075, 0.0085], rough: 0.32, metal: 0, night: 0.03 },
};
const LIGHT = ((v: V3) => v.map((x) => x / Math.hypot(...v)))([0.44, -0.72, 0.9]);
/** The room in each theme: the light the wall throws back on what's screwed to it, how light its plaster
 *  is under the lamp (0 where the page's ground is light already), how dark a shadow is, and how white
 *  the socket is: on a white wall a little less, so its edges show. */
const ROOM = {
  dark: { bounce: [0.03, 0.03, 0.032], plaster: 0.15, shade: 0.56, white: 1 },
  light: { bounce: [0.3, 0.3, 0.3], plaster: 0, shade: 0.3, white: 0.74 },
};
const FLAT = [1, 0, 0, 0, 1, 0, 0, 0, 1];
/** The cable's rings, and the points of one. */
const TS = 110;
const TR = 10;
/** The shadow map's width. */
const SM = 1536;

export interface Thing {
  mesh: keyof typeof MESH | "cable";
  material: keyof typeof MAT;
  /** Column-major. */
  turn?: number[];
  at: V3;
  scale: number;
}
export interface Scene {
  things: Thing[];
  cam: V3;
  /** Pixels in a unit. */
  unit: number;
  power: number;
  room: keyof typeof ROOM;
  /** Where no shadow falls: left, top, right, bottom. */
  clear: [number, number, number, number];
}
export type Renderer = ReturnType<typeof renderer>;

/** Null where the browser has no WebGL 2. Throws where a shader doesn't build. */
export function renderer(canvas: HTMLCanvasElement) {
  const gl = canvas.getContext("webgl2", { antialias: true, alpha: true, premultipliedAlpha: true, powerPreference: "high-performance" });
  if (!gl) return null;

  const shader = (type: number, source: string) => {
    const s = gl.createShader(type)!;
    gl.shaderSource(s, source);
    gl.compileShader(s);
    if (!gl.getShaderParameter(s, gl.COMPILE_STATUS)) throw new Error(gl.getShaderInfoLog(s) ?? "a shader didn't compile");
    return s;
  };
  const program = gl.createProgram();
  gl.attachShader(program, shader(gl.VERTEX_SHADER, VERT));
  gl.attachShader(program, shader(gl.FRAGMENT_SHADER, FRAG));
  gl.linkProgram(program);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) throw new Error(gl.getProgramInfoLog(program) ?? "the program didn't link");
  gl.useProgram(program);
  const places = new Map<string, WebGLUniformLocation | null>();
  const u = (name: string) => {
    if (!places.has(name)) places.set(name, gl.getUniformLocation(program, name));
    return places.get(name)!;
  };

  const upload = (m: { pos: ArrayLike<number>; nor: ArrayLike<number>; idx: number[] }, moves = false): Uploaded => {
    const vao = gl.createVertexArray();
    gl.bindVertexArray(vao);
    const buffer = (place: number, data: ArrayLike<number>) => {
      const b = gl.createBuffer();
      gl.bindBuffer(gl.ARRAY_BUFFER, b);
      gl.bufferData(gl.ARRAY_BUFFER, new Float32Array(data), moves ? gl.DYNAMIC_DRAW : gl.STATIC_DRAW);
      gl.enableVertexAttribArray(place);
      gl.vertexAttribPointer(place, 3, gl.FLOAT, false, 0, 0);
      return b;
    };
    const pos = buffer(0, m.pos);
    const nor = buffer(1, m.nor);
    const idx = gl.createBuffer();
    gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, idx);
    gl.bufferData(gl.ELEMENT_ARRAY_BUFFER, new Uint32Array(m.idx), gl.STATIC_DRAW);
    return { vao, count: m.idx.length, pos, nor, idx };
  };
  const meshes = Object.fromEntries(Object.entries(MESH).map(([k, make]) => [k, upload(make())])) as Record<keyof typeof MESH, Uploaded>;
  const wall = upload({ pos: [0, 0, 0, 1, 0, 0, 0, 1, 0, 1, 1, 0], nor: [0, 0, 1, 0, 0, 1, 0, 0, 1, 0, 0, 1], idx: [0, 1, 2, 1, 3, 2] }, true);
  // The cable: a tube made again from the rope every frame.
  const tubePos = new Float32Array((TS + 1) * TR * 3);
  const tubeNor = new Float32Array((TS + 1) * TR * 3);
  const tubeIdx: number[] = [];
  for (let i = 0; i < TS; i++) {
    for (let j = 0; j < TR; j++) {
      const a = i * TR + j;
      const b = i * TR + ((j + 1) % TR);
      tubeIdx.push(a, b, a + TR, b, b + TR, a + TR);
    }
  }
  const tube = upload({ pos: tubePos, nor: tubeNor, idx: tubeIdx }, true);

  const map = gl.createTexture();
  const frame = gl.createFramebuffer();
  let W = 0;
  let H = 0;
  let mapH = 0;

  function resize(w: number, h: number, ratio: number) {
    if (!gl || !w || !h) return;
    W = w;
    H = h;
    canvas.width = Math.round(w * ratio);
    canvas.height = Math.round(h * ratio);
    mapH = Math.min(2400, Math.round((SM * h) / w));
    gl.bindTexture(gl.TEXTURE_2D, map);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.DEPTH_COMPONENT24, SM, mapH, 0, gl.DEPTH_COMPONENT, gl.UNSIGNED_INT, null);
    for (const k of [gl.TEXTURE_MIN_FILTER, gl.TEXTURE_MAG_FILTER]) gl.texParameteri(gl.TEXTURE_2D, k, gl.NEAREST);
    for (const k of [gl.TEXTURE_WRAP_S, gl.TEXTURE_WRAP_T]) gl.texParameteri(gl.TEXTURE_2D, k, gl.CLAMP_TO_EDGE);
    gl.bindFramebuffer(gl.FRAMEBUFFER, frame);
    gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.DEPTH_ATTACHMENT, gl.TEXTURE_2D, map, 0);
    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    gl.bindVertexArray(wall.vao);
    gl.bindBuffer(gl.ARRAY_BUFFER, wall.pos);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([0, 0, 0, w, 0, 0, 0, h, 0, w, h, 0]), gl.STATIC_DRAW);
  }

  /** The rope's points as a smooth tube of radius `r`. */
  function cable(pts: V3[], r: number) {
    if (!gl) return;
    const n = pts.length;
    const at = (i: number) => pts[Math.max(0, Math.min(n - 1, i))];
    const spline = (t: number): V3 => {
      const f = t * (n - 1);
      const i = Math.min(n - 2, Math.floor(f));
      const k = f - i;
      const [a, b, c, d] = [at(i - 1), at(i), at(i + 1), at(i + 2)];
      const on = (q: 0 | 1 | 2) => 0.5 * (2 * b[q] + (c[q] - a[q]) * k + (2 * a[q] - 5 * b[q] + 4 * c[q] - d[q]) * k * k + (3 * b[q] - a[q] - 3 * c[q] + d[q]) * k * k * k);
      return [on(0), on(1), on(2)];
    };
    let prev = spline(0);
    let N: V3 = [0, 0, 1];
    for (let i = 0; i <= TS; i++) {
      const p = i ? spline(i / TS) : prev;
      const q = spline(Math.min(1, (i + 1) / TS));
      let T: V3 = i < TS ? [q[0] - p[0], q[1] - p[1], q[2] - p[2]] : [p[0] - prev[0], p[1] - prev[1], p[2] - prev[2]];
      const l = Math.hypot(...T) || 1;
      T = [T[0] / l, T[1] / l, T[2] / l];
      const dot = N[0] * T[0] + N[1] * T[1] + N[2] * T[2];
      N = [N[0] - T[0] * dot, N[1] - T[1] * dot, N[2] - T[2] * dot];
      const m = Math.hypot(...N) || 1;
      N = [N[0] / m, N[1] / m, N[2] / m];
      const B: V3 = [T[1] * N[2] - T[2] * N[1], T[2] * N[0] - T[0] * N[2], T[0] * N[1] - T[1] * N[0]];
      for (let j = 0; j < TR; j++) {
        const c = Math.cos((j / TR) * TAU);
        const s = Math.sin((j / TR) * TAU);
        const o = (i * TR + j) * 3;
        for (let k = 0; k < 3; k++) {
          tubeNor[o + k] = N[k] * c + B[k] * s;
          tubePos[o + k] = p[k] + tubeNor[o + k] * r;
        }
      }
      prev = p;
    }
    gl.bindBuffer(gl.ARRAY_BUFFER, tube.pos);
    gl.bufferSubData(gl.ARRAY_BUFFER, 0, tubePos);
    gl.bindBuffer(gl.ARRAY_BUFFER, tube.nor);
    gl.bufferSubData(gl.ARRAY_BUFFER, 0, tubeNor);
  }

  function draw({ things, cam, unit, power, room, clear }: Scene) {
    if (!gl || !W) return;
    const pass = (shadow: boolean) => {
      gl.uniform1i(u("uShadowPass"), shadow ? 1 : 0);
      for (const t of things) {
        const k = MAT[t.material];
        const m = t.mesh === "cable" ? tube : meshes[t.mesh];
        gl.uniformMatrix3fv(u("uR"), false, t.turn ?? FLAT);
        gl.uniform3fv(u("uT"), t.at);
        gl.uniform1f(u("uS"), t.scale);
        gl.uniform3fv(u("uCol"), "white" in k ? k.col.map((c) => c * ROOM[room].white) : k.col);
        gl.uniform1f(u("uRough"), k.rough);
        gl.uniform1f(u("uMetal"), k.metal);
        gl.uniform1f(u("uNight"), k.night);
        gl.bindVertexArray(m.vao);
        gl.drawElements(gl.TRIANGLES, m.count, gl.UNSIGNED_INT, 0);
      }
    };
    gl.enable(gl.DEPTH_TEST);
    gl.uniform2f(u("uSize"), W, H);
    gl.uniform3fv(u("uCam"), cam);
    gl.uniform1f(u("uU"), unit);
    gl.uniform3fv(u("uL"), LIGHT);
    gl.uniform1f(u("uPower"), power);
    gl.uniform3fv(u("uBounce"), ROOM[room].bounce);
    gl.uniform1f(u("uPlaster"), ROOM[room].plaster);
    gl.uniform1f(u("uShade"), ROOM[room].shade);
    gl.uniform4fv(u("uClear"), clear);
    gl.uniform1i(u("uWall"), 0);
    gl.uniform1i(u("uMap"), 0);
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, null);
    gl.bindFramebuffer(gl.FRAMEBUFFER, frame);
    gl.viewport(0, 0, SM, mapH);
    gl.colorMask(false, false, false, false);
    gl.clearDepth(1);
    gl.clear(gl.DEPTH_BUFFER_BIT);
    pass(true);
    gl.colorMask(true, true, true, true);
    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    gl.bindTexture(gl.TEXTURE_2D, map);
    gl.viewport(0, 0, canvas.width, canvas.height);
    gl.clearColor(0, 0, 0, 0);
    gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
    // The wall doesn't write depth: the socket's well is deeper than it.
    gl.uniform1i(u("uShadowPass"), 0);
    gl.uniform1i(u("uWall"), 1);
    gl.depthMask(false);
    gl.uniformMatrix3fv(u("uR"), false, FLAT);
    gl.uniform3f(u("uT"), 0, 0, 0);
    gl.uniform1f(u("uS"), 1);
    gl.bindVertexArray(wall.vao);
    gl.drawElements(gl.TRIANGLES, 6, gl.UNSIGNED_INT, 0);
    gl.depthMask(true);
    gl.uniform1i(u("uWall"), 0);
    pass(false);
  }

  /** Gives back what it keeps on the graphics card. The canvas can be drawn on again after it. */
  function free() {
    if (!gl) return;
    for (const m of [...Object.values(meshes), wall, tube]) {
      gl.deleteVertexArray(m.vao);
      for (const b of [m.pos, m.nor, m.idx]) gl.deleteBuffer(b);
    }
    gl.deleteTexture(map);
    gl.deleteFramebuffer(frame);
    gl.deleteProgram(program);
  }
  return { resize, cable, draw, free };
}
