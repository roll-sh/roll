import { disc, INK, lines, MONO, paper, poly, rng, rule, TAU, txt, type Art, type G } from "./draw";

/** The documents and everything else on the desk that isn't a photograph. `alt` is the colour it was changed to. */
export const DOCUMENTS = {
  invoice: {
    name: "invoice-1042.pdf",
    w: 214,
    h: 290,
    draw(g: G, w: number, h: number) {
      paper(g, w, h);
      g.fillStyle = "#1f49d8";
      g.fillRect(0, 0, w, 7);
      txt(g, "Invoice", 18, 44, 25, { w: 650, ls: -0.05 });
      txt(g, "No. 1042", w - 18, 43, 9.5, { f: MONO, a: "right", c: "#666" });
      txt(g, "Billed to", 18, 70, 8, { c: "#888" });
      txt(g, "The bakery on the corner", 18, 82, 9.5, { w: 500 });
      const rows = [
        ["Bread, sourdough", "24", "96.00"],
        ["Croissants", "60", "108.00"],
        ["Oat milk", "12", "26.40"],
        ["Paper bags", "200", "18.00"],
        ["Delivery", "1", "9.50"],
      ];
      rule(g, 18, 100, w - 36, INK, 1.2);
      rows.forEach(([a, b, c], i) => {
        const y = 117 + i * 20;
        txt(g, a, 18, y, 9);
        txt(g, b, w - 76, y, 8.5, { f: MONO, a: "right", c: "#777" });
        txt(g, c, w - 18, y, 8.5, { f: MONO, a: "right" });
        rule(g, 18, y + 7, w - 36);
      });
      txt(g, "Total", 18, 236, 11, { w: 600 });
      txt(g, "257.90", w - 18, 237, 17, { w: 650, a: "right", ls: -0.03 });
      txt(g, "invoice-1042.pdf", 18, h - 14, 8.5, { f: MONO, c: "#8a8b88" });
    },
  },
  contract: {
    name: "contract-signed.pdf",
    w: 208,
    h: 280,
    draw(g: G, w: number, h: number) {
      const r = rng(3);
      paper(g, w, h, "#fbf8ef");
      txt(g, "Agreement", 20, 42, 20, { w: 600, ls: -0.04 });
      lines(g, 20, 60, w - 40, 6, 9, r);
      lines(g, 20, 126, w - 40, 5, 9, r);
      rule(g, 20, 222, 84, "#333");
      rule(g, 122, 222, 66, "#333");
      g.strokeStyle = "#2039b8";
      g.lineWidth = 1.7;
      g.lineCap = "round";
      g.lineJoin = "round";
      g.beginPath();
      g.moveTo(24, 214);
      g.bezierCurveTo(34, 176, 46, 182, 38, 206);
      g.bezierCurveTo(34, 222, 48, 200, 54, 198);
      g.bezierCurveTo(58, 210, 62, 208, 67, 199);
      g.bezierCurveTo(68, 213, 76, 206, 80, 198);
      g.quadraticCurveTo(88, 214, 106, 196);
      g.stroke();
      g.beginPath();
      g.moveTo(126, 212);
      g.bezierCurveTo(138, 180, 150, 190, 140, 212);
      g.bezierCurveTo(152, 190, 158, 200, 154, 210);
      g.quadraticCurveTo(170, 198, 186, 202);
      g.stroke();
      txt(g, "contract-signed.pdf", 20, h - 16, 8.5, { f: MONO, c: "#8a8778" });
      g.save();
      g.translate(158, 34);
      g.rotate(-0.2);
      g.strokeStyle = "#cf2f4c";
      g.lineWidth = 2;
      g.strokeRect(-28, -11, 56, 20);
      txt(g, "SIGNED", 0, 4.4, 12, { w: 700, c: "#cf2f4c", a: "center" });
      g.restore();
    },
  },
  csv: {
    name: "orders.csv",
    w: 262,
    h: 178,
    draw(g: G, w: number, h: number) {
      paper(g, w, h, "#fff");
      g.fillStyle = "#1c7a4f";
      g.fillRect(0, 0, w, 21);
      txt(g, "orders.csv", 9, 14.5, 9.5, { f: MONO, c: "#fff" });
      const r = rng(6),
        cols = [0, 26, 84, 158, 208];
      g.fillStyle = "#eef3ef";
      g.fillRect(0, 21, w, 16);
      g.fillRect(0, 21, 26, h);
      ["", "id", "customer", "items", "total"].forEach((s, i) => txt(g, s, cols[i] + 6, 32, 8, { f: MONO, c: "#4d6257", w: 600 }));
      const names = ["mira", "tom", "yuki", "ada", "sam", "lena", "ravi", "noor", "ben"];
      for (let i = 0; i < 9; i++) {
        const y = 48 + i * 15.6;
        txt(g, String(i + 1), 20, y, 7.5, { f: MONO, c: "#8a978f", a: "right" });
        [`${1042 + i}`, names[i], String(1 + ((r() * 9) | 0)), (r() * 180 + 6).toFixed(2)].forEach((s, k) => txt(g, s, cols[k + 1] + 6, y, 8, { f: MONO }));
        rule(g, 0, y + 4.5, w, "#dfe6e1");
      }
      cols.slice(1).forEach((x) => {
        g.fillStyle = "#dfe6e1";
        g.fillRect(x, 21, 1, h);
      });
      g.strokeStyle = "#1c7a4f";
      g.lineWidth = 1.8;
      g.strokeRect(84, 68, 74, 15.6);
    },
  },
  report: {
    name: "report-q4.pdf",
    w: 210,
    h: 282,
    draw(g: G, w: number, h: number) {
      paper(g, w, h, "#6a4fe0");
      txt(g, "How the", 18, 44, 27, { w: 650, c: "#fff", ls: -0.05 });
      txt(g, "year went", 18, 72, 27, { w: 650, c: "#fff", ls: -0.05 });
      const v = [0.24, 0.36, 0.3, 0.48, 0.44, 0.62, 0.78, 0.7, 1];
      v.forEach((a, i) => {
        g.fillStyle = i === 8 ? "#ffd84a" : "rgba(255,255,255,.86)";
        g.fillRect(18 + i * 19.6, 240 - a * 138, 14.5, a * 138);
      });
      rule(g, 18, 241, w - 36, "rgba(255,255,255,.7)");
      txt(g, "report-q4.pdf", 18, h - 16, 8.5, { f: MONO, c: "rgba(255,255,255,.8)" });
    },
  },
  logo: {
    name: "logo.svg",
    w: 226,
    h: 190,
    draw(g: G, w: number, h: number, alt?: string) {
      paper(g, w, h, alt || "#0fa37f");
      const cx = w / 2,
        cy = h / 2 - 8;
      g.save();
      g.translate(cx, cy);
      for (let i = 0; i < 6; i++) {
        g.save();
        g.rotate((i / 6) * TAU);
        g.fillStyle = "#fff";
        g.beginPath();
        g.ellipse(0, -31, 14.5, 29, 0, 0, TAU);
        g.fill();
        g.restore();
      }
      disc(g, 0, 0, 12, alt || "#0fa37f");
      g.strokeStyle = "#0a2b66";
      g.lineWidth = 1;
      g.beginPath();
      g.moveTo(-52, -60);
      g.lineTo(52, -60);
      g.stroke();
      disc(g, -52, -60, 2.8, "#0a2b66");
      disc(g, 52, -60, 2.8, "#0a2b66");
      g.fillStyle = "#fff";
      g.fillRect(-3.6, -63.6, 7.2, 7.2);
      g.strokeRect(-3.6, -63.6, 7.2, 7.2);
      g.restore();
      txt(g, "logo.svg", 12, h - 11, 9.5, { f: MONO, c: "#fff" });
    },
  },
  film: {
    name: "launch.mp4",
    w: 408,
    h: 96,
    draw(g: G, w: number, h: number) {
      g.fillStyle = "#101113";
      g.beginPath();
      g.roundRect(0, 0, w, h, 3);
      g.fill();
      for (let x = 8; x < w - 6; x += 13) {
        g.fillStyle = "#e9ece6";
        g.beginPath();
        g.roundRect(x, 5, 7, 7, 1.6);
        g.roundRect(x, h - 12, 7, 7, 1.6);
        g.fill();
      }
      for (let i = 0; i < 5; i++) {
        const x = 6 + i * 80,
          y = 17,
          fw = 76,
          fh = h - 34;
        g.save();
        g.beginPath();
        g.rect(x, y, fw, fh);
        g.clip();
        g.fillStyle = "#8fd2f7";
        g.fillRect(x, y, fw, fh);
        g.fillStyle = "#2f8f5c";
        g.beginPath();
        g.ellipse(x + 38 - i * 6, y + fh + 12, 66, 26, 0, 0, TAU);
        g.fill();
        const t = i / 4,
          by = y + fh * (0.9 - 1.0 * t);
        poly(g, "#fff", x + 33, by, x + 38, by - 20, x + 43, by);
        poly(g, "#e2385a", x + 35.4, by - 10, x + 38, by - 20, x + 40.6, by - 10);
        if (t > 0) for (let k = 0; k < 4; k++) disc(g, x + 38 + (k % 2 ? 2 : -2), by + 5 + k * 6, 3 + k * 1.6, "rgba(255,255,255,.85)");
        g.restore();
      }
    },
  },
  poster: {
    name: "poster-final-2.png",
    w: 208,
    h: 292,
    draw(g: G, w: number, h: number, alt?: string) {
      paper(g, w, h, alt || "#f0436a");
      g.save();
      g.beginPath();
      g.rect(0, 0, w, h);
      g.clip();
      disc(g, w * 0.72, h * 0.75, 80, alt ? "#0c2a78" : "#ffd9e2");
      disc(g, w * 0.3, h * 0.9, 62, alt ? "#fff" : "#5a1030");
      g.restore();
      const c = alt ? "#0c2a78" : "#fff";
      txt(g, "Open", 13, 62, 58, { w: 700, c, ls: -0.065 });
      txt(g, "late", 13, 110, 58, { w: 700, c, ls: -0.065 });
      txt(g, "every Friday", 16, 134, 13, { w: 500, c });
      txt(g, "poster-final-2.png", 14, h - 12, 8.5, { f: MONO, c: alt ? "#0c2a78" : "#fff" });
    },
  },
} satisfies Record<string, Art>;
