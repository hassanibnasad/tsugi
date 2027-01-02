(() => {
  "use strict";

  const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;

  /* ------------------------------------------------------------------------
     1. One Continuous Scroll-Driven Gold Thread (SVG Spine + Traveling Bead)
     ------------------------------------------------------------------------ */
  const spinePath = document.getElementById("spine-live");
  const spineBead = document.getElementById("spine-bead");
  const hudPct = document.getElementById("hud-pct");
  let spineLen = 0;

  if (spinePath && typeof spinePath.getTotalLength === "function") {
    spineLen = spinePath.getTotalLength();
    spinePath.style.strokeDasharray = String(spineLen);
    spinePath.style.strokeDashoffset = String(spineLen);
  }

  let scrollP = 0;
  let smoothP = 0;

  function computeScrollProgress() {
    const max = Math.max(1, document.documentElement.scrollHeight - window.innerHeight);
    return Math.max(0, Math.min(1, (window.scrollY || 0) / max));
  }

  function updateSpine(p) {
    if (spinePath && spineLen > 0) {
      const offset = spineLen * (1 - p);
      spinePath.style.strokeDashoffset = String(offset);

      /* Thread briefly shifts red through the conflict chapter (0.12..0.28), then welds gold */
      const inConflict = p > 0.11 && p < 0.27;
      spinePath.classList.toggle("is-conflict", inConflict);
      spineBead?.classList.toggle("is-conflict", inConflict);

      if (spineBead && typeof spinePath.getPointAtLength === "function") {
        const pt = spinePath.getPointAtLength(spineLen * p);
        spineBead.setAttribute("cx", pt.x.toFixed(2));
        spineBead.setAttribute("cy", pt.y.toFixed(2));
      }
    }
    if (hudPct) {
      hudPct.textContent = `${String(Math.round(p * 100)).padStart(2, "0")}%`;
    }
  }

  /* ------------------------------------------------------------------------
     2. Continuous 3D Morphing Dot-Matrix Geometry (Zero Photos, Infinite DPI)
        Morphs seamlessly across 5 mathematical states as scroll progresses:
        0: Geodesic Vessel Sphere -> 1: Fractured Conflict Clouds ->
        2: libgit2 3D Lattice -> 3: Tier-0 Orbital Rings ->
        4: GBNF Double Helix -> 5: Welded Kintsugi Gold Ring
     ------------------------------------------------------------------------ */
  const canvas = document.getElementById("cloud-canvas");
  const ctx = canvas ? canvas.getContext("2d") : null;
  let w = 0;
  let h = 0;
  let dpr = 1;

  function resize() {
    if (!canvas || !ctx) return;
    dpr = Math.min(window.devicePixelRatio || 1, 2);
    w = window.innerWidth;
    h = window.innerHeight;
    canvas.width = Math.max(1, Math.round(w * dpr));
    canvas.height = Math.max(1, Math.round(h * dpr));
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  }
  resize();
  window.addEventListener("resize", resize, { passive: true });

  const N = window.innerWidth < 720 ? 220 : 420;
  const pts = [];

  for (let i = 0; i < N; i++) {
    const t = i / N;
    const golden = Math.PI * (3 - Math.sqrt(5));

    /* State 0: Fibonacci Geodesic Sphere (with diagonal fracture gap) */
    const sy = 1 - t * 2;
    const sr = Math.sqrt(Math.max(0, 1 - sy * sy));
    const sa = golden * i;
    const sx = Math.cos(sa) * sr;
    const sz = Math.sin(sa) * sr;
    const isSeam = Math.abs(sx * 0.72 + sy * 0.68) < 0.09;

    /* State 1: Two Split Conflict Clouds */
    const side = i % 2 === 0 ? -1 : 1;
    const fx = sx * 0.55 + side * 0.85;
    const fy = sy * 0.65 + side * 0.25;
    const fz = sz * 0.55;

    /* State 2: Orthographic libgit2 3D Lattice Cube */
    const c = Math.ceil(Math.cbrt(N));
    const lx = (((i % c) / Math.max(1, c - 1)) - 0.5) * 1.45;
    const ly = (((Math.floor(i / c) % c) / Math.max(1, c - 1)) - 0.5) * 1.45;
    const lz = (((Math.floor(i / (c * c)) % c) / Math.max(1, c - 1)) - 0.5) * 1.45;

    /* State 3: Concentric Tier-0 Orbital Rings */
    const ring = i % 4;
    const rr = 0.42 + ring * 0.28;
    const ra = (i / (N / 4)) * Math.PI * 2;
    const ox = Math.cos(ra) * rr;
    const oy = (ring - 1.5) * 0.14;
    const oz = Math.sin(ra) * rr;

    /* State 4: GBNF Constrained Double Helix */
    const strand = i % 2 === 0 ? 0 : Math.PI;
    const ht = (t - 0.5) * 2.1;
    const ha = t * Math.PI * 6 + strand;
    const hx = Math.cos(ha) * 0.58;
    const hy = ht;
    const hz = Math.sin(ha) * 0.58;

    /* State 5: Complete Welded Kintsugi Torus Ring */
    const u = (i / N) * Math.PI * 2;
    const v = ((i * 7) % N) / N * Math.PI * 2;
    const R = 0.92;
    const tr = 0.14;
    const kx = (R + tr * Math.cos(v)) * Math.cos(u);
    const ky = (R + tr * Math.cos(v)) * Math.sin(u);
    const kz = tr * Math.sin(v);

    pts.push({
      s: [[sx, sy, sz], [fx, fy, fz], [lx, ly, lz], [ox, oy, oz], [hx, hy, hz], [kx, ky, kz]],
      isSeam,
      isGold: isSeam || ring === 0 || i % 9 === 0,
      phase: i * 0.37,
    });
  }

  const pointer = { x: 0, y: 0, tx: 0, ty: 0 };
  window.addEventListener(
    "pointermove",
    (e) => {
      pointer.tx = (e.clientX / Math.max(1, w)) * 2 - 1;
      pointer.ty = (e.clientY / Math.max(1, h)) * 2 - 1;
    },
    { passive: true }
  );

  function lerp(a, b, t) {
    return a + (b - a) * t;
  }

  function easeInOut(t) {
    return t < 0.5 ? 2 * t * t : 1 - Math.pow(-2 * t + 2, 2) / 2;
  }

  function drawFrame(now) {
    scrollP = computeScrollProgress();
    smoothP += (scrollP - smoothP) * (reducedMotion ? 1 : 0.12);
    updateSpine(smoothP);

    pointer.x += (pointer.tx - pointer.x) * 0.08;
    pointer.y += (pointer.ty - pointer.y) * 0.08;

    if (!ctx) return;
    ctx.clearRect(0, 0, w, h);

    const t = now * 0.0005;
    const scaled = smoothP * 5;
    const i0 = Math.min(4, Math.floor(scaled));
    const i1 = Math.min(5, i0 + 1);
    const localT = easeInOut(scaled - i0);

    const rotY = t * 0.45 + smoothP * Math.PI * 1.4 + pointer.x * 0.35;
    const rotX = 0.24 + Math.sin(t * 0.7) * 0.08 + pointer.y * 0.25;
    const cosY = Math.cos(rotY);
    const sinY = Math.sin(rotY);
    const cosX = Math.cos(rotX);
    const sinX = Math.sin(rotX);

    const span = Math.min(w, h) * 0.32;
    const cx = w * 0.5;
    const cy = h * 0.5;
    const fov = 3.2;

    const inConflict = smoothP > 0.11 && smoothP < 0.27;
    const projected = [];

    for (let i = 0; i < N; i++) {
      const p = pts[i];
      const a = p.s[i0];
      const b = p.s[i1];
      const x = lerp(a[0], b[0], localT);
      const y = lerp(a[1], b[1], localT);
      const z = lerp(a[2], b[2], localT);

      const x1 = x * cosY - z * sinY;
      const z1 = x * sinY + z * cosY;
      const y1 = y * cosX - z1 * sinX;
      const z2 = y * sinX + z1 * cosX;

      const scale = fov / (fov + z2 + 1.4);
      const px = cx + x1 * span * scale;
      const py = cy + y1 * span * scale;
      projected.push({ px, py, z2, scale, p });

      const depthAlpha = Math.max(0.14, Math.min(0.95, (scale - 0.3) * 1.25));
      const size = Math.max(1.2, scale * (p.isGold ? 2.9 : 2.1));

      if (inConflict && p.isSeam) {
        ctx.fillStyle = `rgba(255,58,38,${depthAlpha * 0.92})`;
      } else if (p.isGold || i0 >= 4) {
        ctx.fillStyle = `rgba(236,208,111,${depthAlpha * 0.85})`;
      } else {
        ctx.fillStyle = `rgba(245,242,235,${depthAlpha * 0.58})`;
      }
      ctx.fillRect(px - size * 0.5, py - size * 0.5, size, size);
    }

    /* Draw delicate hairlines between neighboring seam/gold points */
    ctx.lineWidth = 0.7;
    for (let i = 0; i < N - 1; i += 3) {
      const A = projected[i];
      const B = projected[i + 1];
      const dist = Math.hypot(A.px - B.px, A.py - B.py);
      if (dist > 78) continue;
      if (inConflict && A.p.isSeam) {
        ctx.strokeStyle = "rgba(255,58,38,0.22)";
      } else if (A.p.isGold && B.p.isGold) {
        ctx.strokeStyle = "rgba(236,208,111,0.16)";
      } else {
        ctx.strokeStyle = "rgba(245,242,235,0.05)";
      }
      ctx.beginPath();
      ctx.moveTo(A.px, A.py);
      ctx.lineTo(B.px, B.py);
      ctx.stroke();
    }
  }

  let rafId = null;
  function loop(now) {
    drawFrame(now);
    rafId = requestAnimationFrame(loop);
  }

  if (reducedMotion) {
    drawFrame(performance.now());
    window.addEventListener("scroll", () => drawFrame(performance.now()), { passive: true });
  } else {
    rafId = requestAnimationFrame(loop);
    document.addEventListener("visibilitychange", () => {
      if (document.hidden) {
        if (rafId !== null) { cancelAnimationFrame(rafId); rafId = null; }
      } else if (rafId === null) {
        rafId = requestAnimationFrame(loop);
      }
    });
  }
})();
