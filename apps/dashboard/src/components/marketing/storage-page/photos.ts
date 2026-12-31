import { disc, lg, oval, poly, rg, rng, TAU, type G, type Paint } from "./draw";

/** The photographs on the desk, each drawn into `w` by `h`. The colours are the pictures' own. */
export const PHOTOS = {
  lake(g: G, w: number, h: number) {
    const r = rng(4);
    g.fillStyle = lg(g, 0, 0, 0, h * 0.62, "#3a2b6b", "#8a4f9e", "#e58bb0", "#ffd3d6");
    g.fillRect(0, 0, w, h);
    disc(g, w * 0.66, h * 0.43, h * 0.085, "#fff3ea");
    const cols = ["#9c6bb0", "#6d4a93", "#443272", "#241c47"];
    cols.forEach((c, k) => {
      const base = h * (0.47 + k * 0.05),
        amp = h * (0.2 - k * 0.03);
      const ps = [r() * 9, r() * 9, r() * 9];
      g.fillStyle = c;
      g.beginPath();
      g.moveTo(0, h);
      for (let x = 0; x <= w; x += 3) {
        const u = x / w;
        const y = base - amp * (0.5 * Math.abs(Math.sin(u * (2.6 + k) + ps[0])) + 0.28 * Math.abs(Math.sin(u * 7.3 + ps[1])) + 0.1 * Math.sin(u * 23 + ps[2]) + 0.03 * Math.sin(u * 71));
        g.lineTo(x, y);
      }
      g.lineTo(w, h);
      g.fill();
    });
    g.fillStyle = lg(g, 0, h * 0.68, 0, h, "#b8709f", "#5a3b84", "#1d1840");
    g.fillRect(0, h * 0.67, w, h);
    for (let i = 0; i < 90; i++) {
      const y = h * 0.68 + h * 0.32 * (i / 90),
        s = i / 90;
      g.fillStyle = `rgba(255,232,228,${0.5 * (1 - s) * r()})`;
      const ww = w * (0.03 + r() * 0.1) * (1 + s);
      g.fillRect(w * 0.66 - ww / 2 + (r() - 0.5) * w * 0.12 * (0.4 + s), y, ww, 1 + s);
      g.fillStyle = `rgba(20,14,50,${0.16 * r()})`;
      g.fillRect(r() * w, y, w * 0.2 * r(), 1 + s);
    }
  },
  lemons(g: G, w: number, h: number) {
    g.fillStyle = lg(g, 0, 0, w, h, "#5aa9ee", "#3f8ee0");
    g.fillRect(0, 0, w, h);
    const lemon = (x: number, y: number, s: number, a: number) => {
      g.save();
      g.translate(x, y);
      g.rotate(a);
      g.scale(s, s);
      const shape = () => {
        g.beginPath();
        g.moveTo(-50, 0);
        g.bezierCurveTo(-40, -8, -36, -30, 0, -31);
        g.bezierCurveTo(34, -31, 38, -10, 50, -3);
        g.quadraticCurveTo(54, 2, 49, 5);
        g.bezierCurveTo(37, 12, 33, 31, 0, 31);
        g.bezierCurveTo(-35, 31, -40, 9, -50, 5);
        g.closePath();
      };
      g.save();
      g.rotate(-a);
      g.translate(15, 17);
      g.rotate(a);
      shape();
      g.fillStyle = "rgba(14,50,110,.42)";
      g.fill();
      g.restore();
      shape();
      g.fillStyle = rg(g, -12, -14, 4, 62, "#fff27a", "#ffdf2b", "#eab90a", "#b98a06");
      g.fill();
      g.save();
      shape();
      g.clip();
      const r = rng((s * 1000) | 0);
      for (let i = 0; i < 120; i++) disc(g, (r() - 0.5) * 100, (r() - 0.5) * 64, 0.8, r() > 0.5 ? "rgba(255,255,255,.22)" : "rgba(140,95,0,.2)");
      oval(g, -14, -16, 15, 6, -0.3, "rgba(255,255,255,.42)");
      g.restore();
      g.restore();
    };
    const half = (x: number, y: number, R: number) => {
      disc(g, x + R * 0.28, y + R * 0.32, R, "rgba(14,50,110,.42)");
      disc(g, x, y, R, "#f3c913");
      disc(g, x, y, R * 0.93, "#fff9da");
      for (let i = 0; i < 9; i++) {
        g.save();
        g.translate(x, y);
        g.rotate((i / 9) * TAU + 0.2);
        g.beginPath();
        g.moveTo(R * 0.09, 0);
        g.lineTo(R * 0.76, -R * 0.23);
        g.quadraticCurveTo(R * 0.9, 0, R * 0.76, R * 0.23);
        g.closePath();
        g.fillStyle = rg(g, R * 0.5, 0, 0, R * 0.5, "#ffe75e", "#fbd21d");
        g.fill();
        g.restore();
      }
    };
    const s = Math.min(w, h) / 190;
    lemon(w * 0.24, h * 0.27, 1.02 * s, -0.5);
    lemon(w * 0.74, h * 0.2, 0.86 * s, 0.7);
    half(w * 0.6, h * 0.58, 42 * s);
    lemon(w * 0.18, h * 0.78, 0.92 * s, 0.35);
    lemon(w * 0.87, h * 0.9, 0.95 * s, -0.25);
  },
  beach(g: G, w: number, h: number) {
    const r = rng(12);
    g.fillStyle = "#f2dfc0";
    g.fillRect(0, 0, w, h);
    const edge = (o: number) => (y: number) => w * 0.5 + o + Math.sin((y / h) * 5 + 0.6) * w * 0.06 + Math.sin((y / h) * 13) * w * 0.018;
    const fill = (o: number, c: string) => {
      const e = edge(o);
      g.fillStyle = c;
      g.beginPath();
      g.moveTo(0, 0);
      for (let y = 0; y <= h; y += 3) g.lineTo(e(y), y);
      g.lineTo(0, h);
      g.fill();
    };
    fill(w * 0.09, "#dcc49c");
    fill(w * 0.055, "#ffffff");
    fill(w * 0.03, "#a8e6dd");
    fill(-w * 0.03, "#ffffff");
    fill(-w * 0.045, "#5fd0cb");
    fill(-w * 0.17, "rgba(255,255,255,.75)");
    fill(-w * 0.18, "#25aebb");
    fill(-w * 0.34, "#0d8aa6");
    for (let i = 0; i < 260; i++) {
      g.fillStyle = `rgba(255,255,255,${0.12 + r() * 0.2})`;
      g.fillRect(r() * w * 0.5, r() * h, 4 + r() * 12, 0.8);
    }
    for (let i = 0; i < 300; i++) disc(g, w * 0.62 + r() * w * 0.4, r() * h, 0.7, "rgba(140,105,60,.28)");
    const um = (x: number, y: number, R: number, a: string, b: string) => {
      oval(g, x + R * 0.7, y + R * 0.55, R, R * 0.94, 0, "rgba(110,75,40,.33)");
      for (let i = 0; i < 8; i++) {
        g.fillStyle = i % 2 ? a : b;
        g.beginPath();
        g.moveTo(x, y);
        g.arc(x, y, R, (i / 8) * TAU, ((i + 1) / 8) * TAU);
        g.fill();
      }
      disc(g, x, y, R * 0.1, "#fff");
    };
    const towel = (x: number, y: number, c: string, a: number) => {
      g.save();
      g.translate(x, y);
      g.rotate(a);
      g.fillStyle = c;
      g.fillRect(-5, -10, 10, 20);
      g.fillStyle = "rgba(255,255,255,.6)";
      g.fillRect(-5, -6, 10, 2);
      g.fillRect(-5, 4, 10, 2);
      g.restore();
    };
    um(w * 0.76, h * 0.2, 14, "#ef4d6a", "#fff");
    um(w * 0.9, h * 0.44, 13, "#3b7de0", "#fff");
    um(w * 0.72, h * 0.66, 14, "#f5c920", "#fff");
    um(w * 0.93, h * 0.86, 13, "#ef4d6a", "#fff");
    towel(w * 0.88, h * 0.23, "#3aa99a", 0.3);
    towel(w * 0.76, h * 0.46, "#e86a9a", -0.2);
    towel(w * 0.86, h * 0.68, "#6a6ad8", 0.2);
  },
  pool(g: G, w: number, h: number) {
    const r = rng(33);
    g.fillStyle = lg(g, 0, 0, w, h, "#3cc6dc", "#1e9fc6");
    g.fillRect(0, 0, w, h);
    g.lineWidth = 1.6;
    g.lineJoin = "round";
    for (let k = 0; k < 26; k++) {
      g.strokeStyle = `rgba(235,255,255,${0.25 + r() * 0.35})`;
      g.beginPath();
      const cx = r() * w,
        cy = r() * h,
        R = 14 + r() * 24,
        p = r() * 9;
      for (let a = 0; a <= 24; a++) {
        const t = (a / 24) * TAU,
          q = R * (1 + 0.28 * Math.sin(3 * t + p) + 0.14 * Math.sin(5 * t + p * 2));
        g.lineTo(cx + Math.cos(t) * q, cy + Math.sin(t) * q * 0.7);
      }
      g.stroke();
    }
    g.save();
    g.translate(w * 0.56, h * 0.56);
    const R = Math.min(w, h) * 0.27;
    g.lineWidth = R * 0.56;
    g.strokeStyle = "rgba(4,60,100,.35)";
    g.beginPath();
    g.ellipse(R * 0.24, R * 0.32, R, R, 0, 0, TAU);
    g.stroke();
    for (let i = 0; i < 10; i++) {
      g.strokeStyle = i % 2 ? "#ff6f9f" : "#fffdf8";
      g.beginPath();
      g.arc(0, 0, R, (i / 10) * TAU, ((i + 1.02) / 10) * TAU);
      g.stroke();
    }
    g.lineWidth = R * 0.12;
    g.strokeStyle = "rgba(255,255,255,.6)";
    g.lineCap = "round";
    g.beginPath();
    g.arc(0, 0, R * 1.1, 3.5, 4.5);
    g.stroke();
    g.lineWidth = R * 0.14;
    g.strokeStyle = "rgba(120,20,60,.16)";
    g.beginPath();
    g.arc(0, 0, R * 1.2, 0.2, 1.7);
    g.stroke();
    g.restore();
    g.fillStyle = "#f3efe6";
    g.fillRect(0, 0, w, h * 0.15);
    g.fillStyle = "#2a7fb0";
    for (let x = 0; x < w; x += 9) {
      g.fillStyle = (x / 9) % 2 ? "#2a7fb0" : "#5bb8d8";
      g.fillRect(x, h * 0.15, 8, 7);
    }
    g.fillStyle = "rgba(5,60,90,.25)";
    g.fillRect(0, h * 0.15 + 7, w, 7);
  },
  moon(g: G, w: number, h: number) {
    const r = rng(21);
    g.fillStyle = "#070a12";
    g.fillRect(0, 0, w, h);
    for (let i = 0; i < 80; i++) disc(g, r() * w, r() * h, r() * 0.8, `rgba(255,255,255,${r()})`);
    const R = Math.min(w, h) * 0.37,
      x = w * 0.5,
      y = h * 0.5;
    g.save();
    g.beginPath();
    g.arc(x, y, R, 0, TAU);
    g.clip();
    g.fillStyle = "#d9d9d4";
    g.fillRect(0, 0, w, h);
    for (let i = 0; i < 9; i++) disc(g, x + (r() - 0.6) * R * 1.5, y + (r() - 0.6) * R * 1.4, R * (0.12 + r() * 0.24), "rgba(110,112,120,.32)");
    for (let i = 0; i < 46; i++) {
      const cx = x + (r() - 0.5) * 2 * R,
        cy = y + (r() - 0.5) * 2 * R,
        q = R * (0.02 + r() * 0.06);
      disc(g, cx, cy, q, "rgba(120,120,126,.45)");
      disc(g, cx + q * 0.2, cy + q * 0.2, q * 0.8, "rgba(236,236,230,.7)");
    }
    g.fillStyle = rg(g, x - R * 0.5, y - R * 0.3, R * 0.5, R * 1.7, "rgba(7,10,18,0)", "rgba(7,10,18,.97)");
    g.fillRect(0, 0, w, h);
    g.restore();
  },
  egg(g: G, w: number, h: number) {
    g.fillStyle = "#f6c81e";
    g.fillRect(0, 0, w, h);
    const R = Math.min(w, h) * 0.41,
      x = w / 2,
      y = h / 2;
    disc(g, x + 11, y + 14, R, "rgba(120,80,0,.35)");
    disc(g, x, y, R, "#dfe9fb");
    disc(g, x, y, R * 0.98, "#ffffff");
    disc(g, x, y, R * 0.74, lg(g, x - R, y - R, x + R, y + R, "#dbe6f8", "#ffffff"));
    g.beginPath();
    for (let i = 0; i <= 60; i++) {
      const t = (i / 60) * TAU,
        q = R * (0.53 + 0.07 * Math.sin(3 * t + 1) + 0.045 * Math.sin(5 * t));
      g.lineTo(x + Math.cos(t) * q + 3, y + Math.sin(t) * q + 5);
    }
    g.fillStyle = "rgba(70,90,140,.24)";
    g.fill();
    g.beginPath();
    for (let i = 0; i <= 60; i++) {
      const t = (i / 60) * TAU,
        q = R * (0.53 + 0.07 * Math.sin(3 * t + 1) + 0.045 * Math.sin(5 * t));
      g.lineTo(x + Math.cos(t) * q, y + Math.sin(t) * q);
    }
    g.fillStyle = "#fffdf6";
    g.fill();
    g.lineWidth = 1.6;
    g.strokeStyle = "rgba(190,150,80,.55)";
    g.stroke();
    disc(g, x + R * 0.05, y - R * 0.02, R * 0.225, rg(g, x - R * 0.03, y - R * 0.1, 0, R * 0.3, "#ffdf3a", "#f7b500"));
    oval(g, x - R * 0.02, y - R * 0.11, R * 0.07, R * 0.035, -0.5, "rgba(255,255,255,.9)");
    const r = rng(8);
    for (let i = 0; i < 26; i++) disc(g, x + (r() - 0.5) * R, y + (r() - 0.5) * R, 0.9, "rgba(40,30,20,.7)");
  },
  cat(g: G, w: number, h: number) {
    g.fillStyle = "#ef8fb4";
    g.fillRect(0, 0, w, h);
    const x = w * 0.5,
      y = h * 0.62,
      s = Math.min(w, h) / 100;
    g.save();
    g.translate(x, y);
    g.scale(s, s);
    g.fillStyle = "#17161c";
    g.beginPath();
    g.ellipse(0, 62, 46, 48, 0, 0, TAU);
    g.fill();
    g.beginPath();
    g.moveTo(-37, -8);
    g.lineTo(-35, -48);
    g.quadraticCurveTo(-33, -52, -28, -48);
    g.lineTo(-10, -30);
    g.lineTo(10, -30);
    g.lineTo(28, -48);
    g.quadraticCurveTo(33, -52, 35, -48);
    g.lineTo(37, -8);
    g.bezierCurveTo(44, 24, 20, 34, 0, 34);
    g.bezierCurveTo(-20, 34, -44, 24, -37, -8);
    g.fill();
    poly(g, "#e27aa3", -31, -26, -30, -41, -18, -29);
    poly(g, "#e27aa3", 31, -26, 30, -41, 18, -29);
    for (const d of [-1, 1]) {
      oval(g, d * 17, -3, 10.5, 9.5, 0, "#dff04e");
      oval(g, d * 17, -3, 10.5, 9.5, 0, rg(g, d * 17, -3, 2, 11, "rgba(120,190,40,0)", "rgba(90,160,30,.75)"));
      oval(g, d * 17, -3, 3.6, 8.6, 0, "#0b0a0e");
      disc(g, d * 17 - 3, -7, 2, "#fff");
    }
    poly(g, "#e27aa3", -3.6, 11, 3.6, 11, 0, 15);
    g.strokeStyle = "rgba(255,255,255,.75)";
    g.lineWidth = 0.7;
    for (const d of [-1, 1])
      for (const k of [-3, 1, 5]) {
        g.beginPath();
        g.moveTo(d * 13, 15 + k * 0.4);
        g.quadraticCurveTo(d * 30, 12 + k, d * 48, 13 + k * 2.4);
        g.stroke();
      }
    g.restore();
  },
} satisfies Record<string, Paint>;
