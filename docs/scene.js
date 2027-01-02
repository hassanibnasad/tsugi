(() => {
  "use strict";

  const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  const vortexCanvas = document.getElementById("vortex-canvas");
  const voidCanvas = document.getElementById("void-canvas");
  const terrainEl = document.getElementById("hero-terrain");
  const emblemRenderEl = document.getElementById("emblem-render-wrap");
  const emblemEl = document.getElementById("emblem-anchor");
  const heroEl = document.getElementById("top");

  /* Pointer & scroll state (smoothly lerped) */
  const pointer = { x: 0, y: 0, tx: 0, ty: 0 };
  let scrollY = window.scrollY || 0;
  let lastScrollY = scrollY;
  let scrollVelocity = 0;

  window.addEventListener(
    "pointermove",
    (e) => {
      const nx = (e.clientX / Math.max(1, window.innerWidth)) * 2 - 1;
      const ny = (e.clientY / Math.max(1, window.innerHeight)) * 2 - 1;
      pointer.tx = nx;
      pointer.ty = ny;
    },
    { passive: true }
  );

  window.addEventListener(
    "scroll",
    () => {
      scrollY = window.scrollY || 0;
    },
    { passive: true }
  );

  /* Color palette matching the moonlight + kintsugi ember aura */
  const PARTICLE_COLORS = [
    [236, 208, 111], // Kintsugi gold #ECD06F
    [244, 198, 146], // Warm amber ember
    [255, 240, 206], // Incandescent core
    [211, 173, 218], // Dusk violet haze (echoes moody sky highlights)
    [194, 214, 232], // Pale moonlight dust
  ];

  function setupCanvas(canvas) {
    if (!canvas) return null;
    const ctx = canvas.getContext("2d");
    if (!ctx) return null;
    const state = { canvas, ctx, w: 0, h: 0, dpr: 1 };
    state.resize = () => {
      state.dpr = Math.min(window.devicePixelRatio || 1, 2);
      state.w = canvas.clientWidth || window.innerWidth;
      state.h = canvas.clientHeight || window.innerHeight;
      canvas.width = Math.max(1, Math.round(state.w * state.dpr));
      canvas.height = Math.max(1, Math.round(state.h * state.dpr));
      ctx.setTransform(state.dpr, 0, 0, state.dpr, 0, 0);
    };
    state.resize();
    return state;
  }

  const vx = setupCanvas(vortexCanvas);
  const vd = setupCanvas(voidCanvas);

  /* Build razor-sharp pinpoint stardust & sparse warm ember ring around the 3D monolith */
  const HERO_COUNT = window.innerWidth < 720 ? 520 : 1280;
  const heroParticles = [];

  function spawnHeroParticle(initial = false) {
    const angle = Math.random() * Math.PI * 2;
    const bias = Math.pow(Math.random(), 0.85);
    const radius = 0.21 + bias * 0.36;
    const col = PARTICLE_COLORS[Math.floor(Math.random() * PARTICLE_COLORS.length)];
    const isStreak = Math.random() < 0.035;
    const isEmber = Math.random() < 0.08;
    return {
      angle,
      baseAngle: angle,
      radius,
      speed: (0.03 + Math.random() * 0.08) * (Math.random() < 0.25 ? -1 : 1),
      drift: 0.01 + Math.random() * 0.028,
      size: isStreak ? 0.9 + Math.random() * 0.7 : isEmber ? 1.4 + Math.random() * 0.8 : 0.45 + Math.random() * 0.65,
      alpha: isEmber ? 0.65 + Math.random() * 0.35 : 0.25 + Math.random() * 0.6,
      twinkleOffset: Math.random() * Math.PI * 2,
      twinkleSpeed: 1.0 + Math.random() * 2.6,
      z: 0.25 + Math.random() * 0.9,
      col,
      isStreak,
      isEmber,
      life: initial ? Math.random() : 0,
    };
  }

  for (let i = 0; i < HERO_COUNT; i++) {
    heroParticles.push(spawnHeroParticle(true));
  }

  /* Subtle continuous ambient dust motes across the scroll void */
  const VOID_COUNT = window.innerWidth < 720 ? 38 : 84;
  const voidParticles = [];
  for (let i = 0; i < VOID_COUNT; i++) {
    const col = Math.random() < 0.55 ? [236, 208, 111] : [194, 214, 232];
    voidParticles.push({
      x: Math.random(),
      y: Math.random(),
      r: 0.6 + Math.random() * 1.4,
      vx: (Math.random() - 0.5) * 0.00018,
      vy: -0.00012 - Math.random() * 0.00028,
      alpha: 0.08 + Math.random() * 0.22,
      col,
    });
  }

  /* Ultra-tight crisp spark sprite (no fuzzy bokeh wash) */
  const sprites = PARTICLE_COLORS.map(([r, g, b]) => {
    const c = document.createElement("canvas");
    c.width = 16;
    c.height = 16;
    const gctx = c.getContext("2d");
    const grad = gctx.createRadialGradient(8, 8, 0, 8, 8, 8);
    grad.addColorStop(0, `rgba(255,253,248,1)`);
    grad.addColorStop(0.16, `rgba(${r},${g},${b},0.92)`);
    grad.addColorStop(0.36, `rgba(${r},${g},${b},0.16)`);
    grad.addColorStop(1, `rgba(${r},${g},${b},0)`);
    gctx.fillStyle = grad;
    gctx.fillRect(0, 0, 16, 16);
    return c;
  });

  function spriteFor(col) {
    for (let i = 0; i < PARTICLE_COLORS.length; i++) {
      if (PARTICLE_COLORS[i] === col) return sprites[i];
    }
    return sprites[0];
  }

  function renderFrame(now, dt) {
    const t = now * 0.001;

    /* Smooth pointer + scroll velocity */
    pointer.x += (pointer.tx - pointer.x) * Math.min(1, dt * 4.5);
    pointer.y += (pointer.ty - pointer.y) * Math.min(1, dt * 4.5);

    const rawVel = scrollY - lastScrollY;
    lastScrollY = scrollY;
    scrollVelocity += (rawVel - scrollVelocity) * Math.min(1, dt * 7);

    /* Hero camera parallax + scroll zoom */
    const heroH = heroEl ? heroEl.offsetHeight : window.innerHeight;
    const heroProgress = Math.max(0, Math.min(1.4, scrollY / Math.max(1, heroH)));

    if (!reducedMotion && terrainEl && heroProgress < 1.35) {
      const scale = 1.02 + heroProgress * 0.1;
      const tx = pointer.x * -10;
      const ty = pointer.y * -6 + heroProgress * 38;
      terrainEl.style.transform = `translate3d(${tx.toFixed(2)}px, ${ty.toFixed(2)}px, 0) scale(${scale.toFixed(4)})`;
    }

    if (!reducedMotion && heroProgress < 1.25) {
      const ex = pointer.x * 14;
      const ey = pointer.y * 8 - heroProgress * 64;
      const rx = pointer.y * -5.5;
      const ry = pointer.x * 7.5;
      const eScale = Math.max(0.88, 1 - heroProgress * 0.14);
      const tf = `translate3d(${ex.toFixed(2)}px, ${ey.toFixed(2)}px, 0) perspective(1200px) rotateX(${rx.toFixed(2)}deg) rotateY(${ry.toFixed(2)}deg) scale(${eScale.toFixed(4)})`;
      const op = String(Math.max(0, 1 - heroProgress * 1.18).toFixed(3));
      if (emblemRenderEl) {
        emblemRenderEl.style.transform = tf;
        emblemRenderEl.style.opacity = op;
      }
      if (emblemEl) {
        emblemEl.style.transform = tf;
        emblemEl.style.opacity = op;
      }
    }

    /* Render crisp ember & stardust ring around the monolith (keeping hollow center clear) */
    if (vx && heroProgress < 1.3) {
      const { ctx, w, h } = vx;
      ctx.clearRect(0, 0, w, h);

      const cx = w * 0.5 + pointer.x * 16;
      const cy = h * 0.47 + pointer.y * 10 - heroProgress * 56;
      const baseSpan = Math.min(w, h) * 0.92;
      const burst = 1 + Math.min(0.85, Math.abs(scrollVelocity) * 0.01 + heroProgress * 0.5);

      /* Whisper-subtle rim glow — keeps mountain ridges sharp and dark */
      const corona = ctx.createRadialGradient(cx, cy, baseSpan * 0.12, cx, cy, baseSpan * 0.42);
      corona.addColorStop(0, "rgba(246, 214, 152, 0.11)");
      corona.addColorStop(0.55, "rgba(218, 174, 114, 0.04)");
      corona.addColorStop(1, "rgba(0, 0, 0, 0)");
      ctx.globalCompositeOperation = "lighter";
      ctx.fillStyle = corona;
      ctx.fillRect(0, 0, w, h);

      const clearRx = Math.min(w * 0.24, 240);
      const clearRy = Math.min(h * 0.14, 96);

      for (let i = 0; i < heroParticles.length; i++) {
        const p = heroParticles[i];
        p.angle += p.speed * dt * (0.4 + p.z * 0.3);
        p.radius += p.drift * dt * 0.14;
        if (p.radius > 0.6) {
          p.radius = 0.2 + Math.random() * 0.08;
          p.angle = Math.random() * Math.PI * 2;
        }

        const r = p.radius * baseSpan * burst;
        const px = cx + Math.cos(p.angle) * r * 1.24;
        const py = cy + Math.sin(p.angle) * r * 0.72;
        if (px < -20 || px > w + 20 || py < -20 || py > h + 20) continue;

        /* Fade particles out cleanly inside the hollow PLAY DEMO glass window */
        const dx = (px - cx) / clearRx;
        const dy = (py - cy) / clearRy;
        const normDist = dx * dx + dy * dy;
        if (normDist < 0.85) continue;
        const centerFade = Math.min(1, (normDist - 0.85) / 0.65);

        const twinkle = 0.58 + 0.42 * Math.sin(t * p.twinkleSpeed + p.twinkleOffset);
        const fadeEdge = p.radius > 0.46 ? (0.6 - p.radius) / 0.14 : 1;
        const alpha = Math.max(0, Math.min(1, p.alpha * twinkle * fadeEdge * centerFade * (1 - heroProgress * 0.8)));
        if (alpha <= 0.03) continue;

        ctx.globalAlpha = alpha;
        if (p.isStreak) {
          const [cr, cg, cb] = p.col;
          const tail = 6 + Math.abs(scrollVelocity) * 0.22;
          ctx.strokeStyle = `rgba(${cr},${cg},${cb},${alpha * 0.85})`;
          ctx.lineWidth = 0.85;
          ctx.beginPath();
          ctx.moveTo(px, py);
          ctx.lineTo(px + Math.cos(p.angle) * tail, py + Math.sin(p.angle) * tail * 0.72);
          ctx.stroke();
        } else if (p.isEmber) {
          const s = p.size * 2.1;
          ctx.drawImage(spriteFor(p.col), px - s, py - s, s * 2, s * 2);
        } else {
          const [cr, cg, cb] = p.col;
          ctx.fillStyle = `rgba(${cr},${cg},${cb},1)`;
          const d = p.size * 1.45;
          ctx.fillRect(px - d * 0.5, py - d * 0.5, d, d);
        }
      }
      ctx.globalAlpha = 1;
      ctx.globalCompositeOperation = "source-over";
    }

    /* Render subtle drifting ambient dust across the dark scroll void */
    if (vd) {
      const { ctx, w, h } = vd;
      ctx.clearRect(0, 0, w, h);
      const voidFade = Math.max(0, Math.min(1, (heroProgress - 0.4) * 1.4));
      if (voidFade > 0.01) {
        for (let i = 0; i < voidParticles.length; i++) {
          const p = voidParticles[i];
          p.x = (p.x + p.vx + 1) % 1;
          p.y = (p.y + p.vy - scrollVelocity * 0.0001 + 1) % 1;
          const [r, g, b] = p.col;
          ctx.fillStyle = `rgba(${r},${g},${b},${p.alpha * voidFade})`;
          ctx.beginPath();
          ctx.arc(p.x * w, p.y * h, p.r, 0, Math.PI * 2);
          ctx.fill();
        }
      }
    }
  }

  let rafId = null;
  let lastNow = performance.now();
  let running = true;

  function loop(now) {
    if (!running) return;
    const dt = Math.min(0.05, Math.max(0.001, (now - lastNow) * 0.001));
    lastNow = now;
    renderFrame(now, dt);
    rafId = requestAnimationFrame(loop);
  }

  function start() {
    if (rafId !== null || document.hidden) return;
    running = true;
    lastNow = performance.now();
    rafId = requestAnimationFrame(loop);
  }

  function stop() {
    running = false;
    if (rafId !== null) {
      cancelAnimationFrame(rafId);
      rafId = null;
    }
  }

  window.addEventListener(
    "resize",
    () => {
      vx?.resize();
      vd?.resize();
      if (reducedMotion) renderFrame(performance.now(), 0.016);
    },
    { passive: true }
  );

  document.addEventListener("visibilitychange", () => {
    if (document.hidden) stop();
    else if (!reducedMotion) start();
  });

  if (reducedMotion) {
    renderFrame(performance.now(), 0.016);
  } else {
    start();
  }
})();
