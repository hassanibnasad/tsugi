(() => {
  "use strict";

  const reduced = window.matchMedia("(prefers-reduced-motion: reduce)").matches;

  /* ------------------------------------------------------------------------
     1. Drifting Autumn Maple / Ginkgo Gold Leaves on the Cover Spread
     ------------------------------------------------------------------------ */
  const leafCanvas = document.getElementById("leaf-canvas");
  if (leafCanvas && !reduced) {
    const lctx = leafCanvas.getContext("2d");
    let lw = 0;
    let lh = 0;
    const resizeLeaves = () => {
      const dpr = Math.min(window.devicePixelRatio || 1, 2);
      lw = leafCanvas.clientWidth || window.innerWidth;
      lh = leafCanvas.clientHeight || window.innerHeight;
      leafCanvas.width = Math.max(1, Math.round(lw * dpr));
      leafCanvas.height = Math.max(1, Math.round(lh * dpr));
      lctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    };
    resizeLeaves();
    window.addEventListener("resize", resizeLeaves, { passive: true });

    const leafColors = ["#ecd06f", "#d93b25", "#0d8dfb", "#e6b83f"];
    const leaves = Array.from({ length: window.innerWidth < 640 ? 12 : 22 }, (_, i) => ({
      x: Math.random() * lw,
      y: Math.random() * lh,
      size: 7 + Math.random() * 8,
      vx: 0.35 + Math.random() * 0.55,
      vy: 0.55 + Math.random() * 0.75,
      rot: Math.random() * Math.PI * 2,
      vr: (Math.random() - 0.5) * 0.04,
      sway: Math.random() * Math.PI * 2,
      col: leafColors[i % leafColors.length],
    }));

    let mx = 0;
    window.addEventListener("pointermove", (e) => {
      mx = ((e.clientX / Math.max(1, window.innerWidth)) - 0.5) * 1.4;
    }, { passive: true });

    function drawLeaf(ctx, lf) {
      ctx.save();
      ctx.translate(lf.x, lf.y);
      ctx.rotate(lf.rot);
      ctx.fillStyle = lf.col;
      ctx.strokeStyle = "#141210";
      ctx.lineWidth = 2;
      ctx.beginPath();
      ctx.moveTo(0, lf.size);
      ctx.quadraticCurveTo(-lf.size * 1.1, -lf.size * 0.1, 0, -lf.size);
      ctx.quadraticCurveTo(lf.size * 1.1, -lf.size * 0.1, 0, lf.size);
      ctx.closePath();
      ctx.fill();
      ctx.stroke();
      ctx.restore();
    }

    let lraf = null;
    function stepLeaves() {
      lctx.clearRect(0, 0, lw, lh);
      for (const lf of leaves) {
        lf.sway += 0.025;
        lf.x += lf.vx + Math.sin(lf.sway) * 0.65 + mx;
        lf.y += lf.vy;
        lf.rot += lf.vr;
        if (lf.y > lh + 24) { lf.y = -24; lf.x = Math.random() * lw; }
        if (lf.x > lw + 24) lf.x = -24;
        if (lf.x < -24) lf.x = lw + 24;
        drawLeaf(lctx, lf);
      }
      lraf = requestAnimationFrame(stepLeaves);
    }
    lraf = requestAnimationFrame(stepLeaves);

    document.addEventListener("visibilitychange", () => {
      if (document.hidden) {
        if (lraf) { cancelAnimationFrame(lraf); lraf = null; }
      } else if (!lraf) {
        lraf = requestAnimationFrame(stepLeaves);
      }
    });
  }

  /* ------------------------------------------------------------------------
     2. Interactive Koi Pond (Swimming Ink Koi + Ripples + Buoyant Lockfiles)
     ------------------------------------------------------------------------ */
  const pond = document.getElementById("pond-canvas");
  if (pond) {
    const ctx = pond.getContext("2d");
    let pw = 0;
    let ph = 0;

    const TILES = [
      "<10ms libgit2",
      "<2ms Tier-0",
      "80+ rules",
      "Cargo.lock",
      "pnpm-lock.yaml",
      "uv.lock",
      "go.sum",
      "yarn.lock",
      "poetry.lock",
      "Gemfile.lock",
      "bun.lock",
    ];

    let tiles = [];
    const ripples = [];
    const kois = [
      { x: 0.25, y: 0.35, a: 0.3, s: 1.0, col: "#fffdf7", spot: "#d93b25", phase: 0 },
      { x: 0.72, y: 0.62, a: 2.6, s: 0.9, col: "#ecd06f", spot: "#141210", phase: 2.1 },
      { x: 0.52, y: 0.22, a: 1.2, s: 0.78, col: "#d93b25", spot: "#fffdf7", phase: 4.2 },
    ];

    function layoutTiles() {
      tiles = TILES.map((text, i) => {
        const cols = pw < 520 ? 2 : 4;
        const row = Math.floor(i / cols);
        const col = i % cols;
        const rx = (col + 0.5) / cols;
        const ry = (row + 0.55) / Math.ceil(TILES.length / cols);
        return {
          text,
          hx: pw * (0.12 + rx * 0.76),
          hy: ph * (0.2 + ry * 0.62),
          x: pw * (0.12 + rx * 0.76),
          y: ph * (0.2 + ry * 0.62),
          vx: 0,
          vy: 0,
          rot: ((i % 5) - 2) * 0.04,
        };
      });
    }

    function resizePond() {
      const dpr = Math.min(window.devicePixelRatio || 1, 2);
      pw = pond.clientWidth || 800;
      ph = pond.clientHeight || 380;
      pond.width = Math.max(1, Math.round(pw * dpr));
      pond.height = Math.max(1, Math.round(ph * dpr));
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      layoutTiles();
    }
    resizePond();
    window.addEventListener("resize", resizePond, { passive: true });

    function pushRipple(x, y, force = 1) {
      ripples.push({ x, y, r: 6, maxR: 120 * force, alpha: 0.9 });
      for (const t of tiles) {
        const dx = t.x - x;
        const dy = t.y - y;
        const d = Math.hypot(dx, dy);
        if (d < 130 && d > 0.1) {
          const push = ((130 - d) / 130) * 5.2 * force;
          t.vx += (dx / d) * push;
          t.vy += (dy / d) * push;
        }
      }
    }

    let lastRippleAt = 0;
    pond.addEventListener("pointermove", (e) => {
      const rect = pond.getBoundingClientRect();
      const now = performance.now();
      if (now - lastRippleAt > 90) {
        pushRipple(e.clientX - rect.left, e.clientY - rect.top, 0.75);
        lastRippleAt = now;
      }
    });
    pond.addEventListener("click", (e) => {
      const rect = pond.getBoundingClientRect();
      pushRipple(e.clientX - rect.left, e.clientY - rect.top, 1.35);
    });

    function drawKoi(k) {
      const kx = k.x * pw;
      const ky = k.y * ph;
      const wag = Math.sin(k.phase) * 0.22;
      ctx.save();
      ctx.translate(kx, ky);
      ctx.rotate(k.a + wag * 0.35);
      ctx.scale(k.s, k.s);

      /* Tail */
      ctx.fillStyle = k.spot;
      ctx.strokeStyle = "#141210";
      ctx.lineWidth = 2.5;
      ctx.beginPath();
      ctx.moveTo(-22, 0);
      ctx.lineTo(-40, -12 + wag * 18);
      ctx.lineTo(-34, wag * 10);
      ctx.lineTo(-40, 12 + wag * 18);
      ctx.closePath();
      ctx.fill();
      ctx.stroke();

      /* Body */
      ctx.fillStyle = k.col;
      ctx.beginPath();
      ctx.ellipse(0, 0, 26, 11, 0, 0, Math.PI * 2);
      ctx.fill();
      ctx.stroke();

      /* Spot */
      ctx.fillStyle = k.spot;
      ctx.beginPath();
      ctx.ellipse(6, -2, 8, 5, 0.3, 0, Math.PI * 2);
      ctx.fill();

      /* Eye */
      ctx.fillStyle = "#141210";
      ctx.beginPath();
      ctx.arc(17, -4, 2, 0, Math.PI * 2);
      ctx.arc(17, 4, 2, 0, Math.PI * 2);
      ctx.fill();

      ctx.restore();
    }

    function drawPond() {
      /* Stylized electric-blue water + comic wave lines */
      ctx.fillStyle = "#0d8dfb";
      ctx.fillRect(0, 0, pw, ph);

      ctx.strokeStyle = "rgba(255, 253, 247, 0.16)";
      ctx.lineWidth = 2;
      for (let y = 38; y < ph; y += 52) {
        ctx.beginPath();
        for (let x = 0; x <= pw; x += 28) {
          const wy = y + Math.sin(x * 0.025 + performance.now() * 0.0012 + y) * 5;
          if (x === 0) ctx.moveTo(x, wy);
          else ctx.lineTo(x, wy);
        }
        ctx.stroke();
      }

      /* Koi fish swimming gently */
      for (const k of kois) {
        if (!reduced) {
          k.phase += 0.09;
          k.a += Math.sin(k.phase * 0.15) * 0.008;
          k.x += Math.cos(k.a) * 0.0009;
          k.y += Math.sin(k.a) * 0.0014;
          if (k.x < 0.08 || k.x > 0.92) k.a = Math.PI - k.a;
          if (k.y < 0.14 || k.y > 0.86) k.a = -k.a;
        }
        drawKoi(k);
      }

      /* Expanding comic ripples */
      for (let i = ripples.length - 1; i >= 0; i--) {
        const rp = ripples[i];
        rp.r += 2.6;
        rp.alpha -= 0.016;
        if (rp.alpha <= 0 || rp.r > rp.maxR) {
          ripples.splice(i, 1);
          continue;
        }
        ctx.strokeStyle = `rgba(255, 253, 247, ${rp.alpha.toFixed(2)})`;
        ctx.lineWidth = 2.5;
        ctx.beginPath();
        ctx.arc(rp.x, rp.y, rp.r, 0, Math.PI * 2);
        ctx.stroke();
      }

      /* Floating paper lockfile tiles */
      ctx.font = "700 11.5px 'IBM Plex Mono', monospace";
      ctx.textAlign = "center";
      ctx.textBaseline = "middle";
      for (const t of tiles) {
        if (!reduced) {
          t.vx += (t.hx - t.x) * 0.025;
          t.vy += (t.hy - t.y) * 0.025;
          t.vx *= 0.88;
          t.vy *= 0.88;
          t.x += t.vx;
          t.y += t.vy;
        }
        const tw = ctx.measureText(t.text).width + 20;
        const th = 28;
        ctx.save();
        ctx.translate(t.x, t.y);
        ctx.rotate(t.rot + t.vx * 0.02);
        /* Hard ink shadow */
        ctx.fillStyle = "#141210";
        ctx.fillRect(-tw / 2 + 3, -th / 2 + 3, tw, th);
        /* Paper card */
        ctx.fillStyle = t.text.startsWith("<") || t.text.startsWith("80") ? "#ecd06f" : "#fffdf7";
        ctx.strokeStyle = "#141210";
        ctx.lineWidth = 2;
        ctx.fillRect(-tw / 2, -th / 2, tw, th);
        ctx.strokeRect(-tw / 2, -th / 2, tw, th);
        ctx.fillStyle = "#141210";
        ctx.fillText(t.text, 0, 1);
        ctx.restore();
      }

      if (!reduced) requestAnimationFrame(drawPond);
    }

    drawPond();
  }
})();
