/* ==========================================================================
   TSUGI (次) — Atmospheric Kintsugi Fracture & Seam Canvas
   Renders fractured monochrome architectural shards, subtle lattice dust,
   and sharp #ECD06F kintsugi joinery seams with pointer/scroll reactivity.
   Zero neon blur, zero glowing halos, respects prefers-reduced-motion.
   ========================================================================== */

(function initHeroCanvas() {
  const canvas = document.getElementById("hero-canvas");
  if (!canvas) return;

  const ctx = canvas.getContext("2d");
  if (!ctx) return;

  const reducedMotionQuery = window.matchMedia("(prefers-reduced-motion: reduce)");
  let reducedMotion = reducedMotionQuery.matches;

  let width = 0;
  let height = 0;
  let dpr = 1;
  let rafId = null;
  let isHeroIntersecting = true;
  let isTabVisible = !document.hidden;

  const pointer = {
    x: 0.5,
    y: 0.45,
    targetX: 0.5,
    targetY: 0.45,
    active: false,
  };

  let scrollFraction = 0;
  let introProgress = reducedMotion ? 1 : 0;
  const startTime = performance.now();

  // Architectural fractured shard polygons (normalized 0..1 coordinates)
  // Designed as paired halves flanking diagonal kintsugi fault lines
  const SHARDS = [
    {
      pts: [
        [0.06, 0.18],
        [0.24, 0.12],
        [0.29, 0.34],
        [0.11, 0.42],
      ],
      drift: [-0.018, -0.012],
      depth: 0.7,
      tone: "rgba(244, 242, 236, 0.032)",
      stroke: "rgba(244, 242, 236, 0.11)",
    },
    {
      pts: [
        [0.25, 0.11],
        [0.48, 0.16],
        [0.43, 0.38],
        [0.30, 0.34],
      ],
      drift: [0.012, -0.016],
      depth: 1.0,
      tone: "rgba(244, 242, 236, 0.022)",
      stroke: "rgba(244, 242, 236, 0.09)",
    },
    {
      pts: [
        [0.49, 0.15],
        [0.72, 0.09],
        [0.67, 0.33],
        [0.44, 0.38],
      ],
      drift: [0.022, -0.01],
      depth: 0.85,
      tone: "rgba(244, 242, 236, 0.028)",
      stroke: "rgba(244, 242, 236, 0.1)",
    },
    {
      pts: [
        [0.73, 0.09],
        [0.94, 0.21],
        [0.88, 0.46],
        [0.68, 0.34],
      ],
      drift: [0.016, 0.014],
      depth: 0.65,
      tone: "rgba(244, 242, 236, 0.02)",
      stroke: "rgba(244, 242, 236, 0.08)",
    },
    {
      pts: [
        [0.10, 0.44],
        [0.30, 0.36],
        [0.36, 0.64],
        [0.16, 0.74],
      ],
      drift: [-0.02, 0.014],
      depth: 0.9,
      tone: "rgba(244, 242, 236, 0.026)",
      stroke: "rgba(244, 242, 236, 0.1)",
    },
    {
      pts: [
        [0.31, 0.36],
        [0.57, 0.41],
        [0.52, 0.69],
        [0.37, 0.64],
      ],
      drift: [0.008, 0.018],
      depth: 1.15,
      tone: "rgba(244, 242, 236, 0.036)",
      stroke: "rgba(244, 242, 236, 0.13)",
    },
    {
      pts: [
        [0.58, 0.40],
        [0.87, 0.47],
        [0.81, 0.76],
        [0.53, 0.69],
      ],
      drift: [0.018, 0.012],
      depth: 0.95,
      tone: "rgba(244, 242, 236, 0.024)",
      stroke: "rgba(244, 242, 236, 0.1)",
    },
    {
      pts: [
        [0.18, 0.76],
        [0.51, 0.71],
        [0.46, 0.90],
        [0.12, 0.88],
      ],
      drift: [-0.012, 0.02],
      depth: 0.6,
      tone: "rgba(244, 242, 236, 0.018)",
      stroke: "rgba(244, 242, 236, 0.08)",
    },
  ];

  // Primary & secondary sharp kintsugi joinery seams across the shard lattice
  const SEAMS = [
    {
      pts: [
        [0.03, 0.79],
        [0.17, 0.74],
        [0.30, 0.63],
        [0.31, 0.36],
        [0.44, 0.38],
        [0.67, 0.33],
        [0.73, 0.09],
        [0.95, 0.05],
      ],
      width: 1.6,
      alpha: 0.9,
      delay: 0.0,
    },
    {
      pts: [
        [0.07, 0.43],
        [0.30, 0.35],
        [0.57, 0.40],
        [0.88, 0.47],
        [0.97, 0.44],
      ],
      width: 1.15,
      alpha: 0.62,
      delay: 0.18,
    },
    {
      pts: [
        [0.24, 0.12],
        [0.30, 0.35],
        [0.37, 0.64],
        [0.52, 0.70],
        [0.82, 0.77],
      ],
      width: 1.0,
      alpha: 0.48,
      delay: 0.28,
    },
  ];

  // Fine architectural dust specks (deterministic PRNG)
  const SPECKS = [];
  let seed = 4099;
  function nextRand() {
    seed = (seed * 1664525 + 1013904223) % 4294967296;
    return seed / 4294967296;
  }
  for (let i = 0; i < 64; i++) {
    SPECKS.push({
      x: nextRand(),
      y: nextRand(),
      size: 0.8 + nextRand() * 1.4,
      alpha: 0.06 + nextRand() * 0.16,
      depth: 0.3 + nextRand() * 0.9,
      gold: i % 11 === 0,
    });
  }

  function resize() {
    const rect = canvas.getBoundingClientRect();
    width = Math.max(1, Math.floor(rect.width));
    height = Math.max(1, Math.floor(rect.height));
    dpr = Math.min(window.devicePixelRatio || 1, 2);
    canvas.width = Math.floor(width * dpr);
    canvas.height = Math.floor(height * dpr);
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    if (reducedMotion) {
      drawFrame(performance.now());
    }
  }

  function easeOutCubic(t) {
    const clamped = Math.max(0, Math.min(1, t));
    return 1 - Math.pow(1 - clamped, 3);
  }

  function drawArchitecturalGrid() {
    const cols = width < 768 ? 6 : 12;
    const colW = width / cols;
    ctx.strokeStyle = "rgba(244, 242, 236, 0.045)";
    ctx.lineWidth = 1;

    ctx.beginPath();
    for (let i = 1; i < cols; i++) {
      const x = Math.round(i * colW) + 0.5;
      ctx.moveTo(x, 0);
      ctx.lineTo(x, height);
    }
    const rows = 5;
    for (let r = 1; r < rows; r++) {
      const y = Math.round((r * height) / rows) + 0.5;
      ctx.moveTo(0, y);
      ctx.lineTo(width, y);
    }
    ctx.stroke();
  }

  function drawPartialPolyline(points, progress, ox, oy) {
    if (points.length < 2 || progress <= 0) return;

    const segLengths = [];
    let total = 0;
    const coords = points.map(([px, py]) => [px * width + ox, py * height + oy]);

    for (let i = 1; i < coords.length; i++) {
      const dx = coords[i][0] - coords[i - 1][0];
      const dy = coords[i][1] - coords[i - 1][1];
      const len = Math.hypot(dx, dy);
      segLengths.push(len);
      total += len;
    }

    let remaining = total * Math.max(0, Math.min(1, progress));
    ctx.beginPath();
    ctx.moveTo(coords[0][0], coords[0][1]);

    for (let i = 0; i < segLengths.length; i++) {
      const len = segLengths[i];
      if (remaining >= len) {
        ctx.lineTo(coords[i + 1][0], coords[i + 1][1]);
        remaining -= len;
      } else if (remaining > 0) {
        const ratio = remaining / len;
        const x = coords[i][0] + (coords[i + 1][0] - coords[i][0]) * ratio;
        const y = coords[i][1] + (coords[i + 1][1] - coords[i][1]) * ratio;
        ctx.lineTo(x, y);
        break;
      } else {
        break;
      }
    }
    ctx.stroke();

    // Small crisp gold joinery tick marks at vertices already reached
    let covered = 0;
    const targetLen = total * Math.max(0, Math.min(1, progress));
    ctx.fillStyle = "#ecd06f";
    for (let i = 1; i < coords.length - 1; i++) {
      covered += segLengths[i - 1];
      if (covered <= targetLen) {
        ctx.fillRect(coords[i][0] - 2, coords[i][1] - 2, 4, 4);
      }
    }
  }

  function drawFrame(now) {
    ctx.clearRect(0, 0, width, height);

    if (!reducedMotion) {
      pointer.x += (pointer.targetX - pointer.x) * 0.08;
      pointer.y += (pointer.targetY - pointer.y) * 0.08;
      introProgress = Math.min(1, (now - startTime) / 1400);
    } else {
      pointer.x = 0.5;
      pointer.y = 0.45;
      introProgress = 1;
    }

    const easedIntro = easeOutCubic(introProgress);
    const fractureSeparation = reducedMotion
      ? 0
      : (1 - easedIntro) * 1.15 + scrollFraction * 0.55;

    const pxOffset = (pointer.x - 0.5) * (width < 768 ? 10 : 28);
    const pyOffset = (pointer.y - 0.5) * (width < 768 ? 8 : 20);

    drawArchitecturalGrid();

    // Dust specks
    for (let i = 0; i < SPECKS.length; i++) {
      const s = SPECKS[i];
      const sx = s.x * width - pxOffset * s.depth * 0.45;
      const sy = s.y * height - pyOffset * s.depth * 0.45;
      ctx.fillStyle = s.gold
        ? `rgba(236, 208, 111, ${s.alpha * 1.8})`
        : `rgba(244, 242, 236, ${s.alpha})`;
      ctx.fillRect(sx, sy, s.size, s.size);
    }

    // Fractured architectural shards locking together along kintsugi seams
    for (let i = 0; i < SHARDS.length; i++) {
      const shard = SHARDS[i];
      const driftX = shard.drift[0] * width * fractureSeparation;
      const driftY = shard.drift[1] * height * fractureSeparation;
      const parX = -pxOffset * shard.depth * 0.5;
      const parY = -pyOffset * shard.depth * 0.5;

      ctx.beginPath();
      for (let j = 0; j < shard.pts.length; j++) {
        const vx = shard.pts[j][0] * width + driftX + parX;
        const vy = shard.pts[j][1] * height + driftY + parY;
        if (j === 0) ctx.moveTo(vx, vy);
        else ctx.lineTo(vx, vy);
      }
      ctx.closePath();
      ctx.fillStyle = shard.tone;
      ctx.fill();
      ctx.strokeStyle = shard.stroke;
      ctx.lineWidth = 1;
      ctx.stroke();
    }

    // Sharp #ECD06F Kintsugi seams (zero blur/glow)
    for (let i = 0; i < SEAMS.length; i++) {
      const seam = SEAMS[i];
      const localProgress = reducedMotion
        ? 1
        : Math.max(0, Math.min(1, (easedIntro - seam.delay) / (1 - seam.delay)));
      ctx.strokeStyle = `rgba(236, 208, 111, ${seam.alpha})`;
      ctx.lineWidth = seam.width;
      ctx.lineJoin = "miter";
      ctx.lineCap = "square";
      drawPartialPolyline(seam.pts, localProgress, -pxOffset * 0.35, -pyOffset * 0.35);
    }

    if (!reducedMotion && isHeroIntersecting && isTabVisible) {
      rafId = window.requestAnimationFrame(drawFrame);
    } else {
      rafId = null;
    }
  }

  function handlePointerMove(e) {
    if (reducedMotion || !isHeroIntersecting || !isTabVisible) return;
    const rect = canvas.getBoundingClientRect();
    if (!rect.width || !rect.height) return;
    pointer.targetX = (e.clientX - rect.left) / rect.width;
    pointer.targetY = (e.clientY - rect.top) / rect.height;
    pointer.active = true;
  }

  function handleScroll() {
    const hero = document.getElementById("chapter-00");
    if (!hero) return;
    const rect = hero.getBoundingClientRect();
    const h = Math.max(1, rect.height);
    scrollFraction = Math.max(0, Math.min(1, -rect.top / h));
  }

  function stopLoop() {
    if (rafId) {
      window.cancelAnimationFrame(rafId);
      rafId = null;
    }
  }

  function startLoop() {
    stopLoop();
    if (reducedMotion) {
      drawFrame(performance.now());
    } else if (isHeroIntersecting && isTabVisible) {
      rafId = window.requestAnimationFrame(drawFrame);
    }
  }

  const heroTarget = document.getElementById("chapter-00") || canvas;
  if ("IntersectionObserver" in window && heroTarget) {
    const observer = new IntersectionObserver(
      (entries) => {
        const entry = entries[0];
        if (!entry) return;
        isHeroIntersecting = entry.isIntersecting;
        if (isHeroIntersecting && isTabVisible) {
          startLoop();
        } else {
          stopLoop();
        }
      },
      { threshold: 0.01 }
    );
    observer.observe(heroTarget);
  }

  document.addEventListener("visibilitychange", () => {
    isTabVisible = !document.hidden;
    if (isTabVisible && isHeroIntersecting) {
      startLoop();
    } else {
      stopLoop();
    }
  });

  window.addEventListener("resize", resize);
  window.addEventListener("pointermove", handlePointerMove, { passive: true });
  window.addEventListener("scroll", handleScroll, { passive: true });
  reducedMotionQuery.addEventListener("change", (ev) => {
    reducedMotion = ev.matches;
    startLoop();
  });

  resize();
  handleScroll();
  startLoop();
})();
