(() => {
  "use strict";

  const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  const vortexCanvas = document.getElementById("vortex-canvas");
  const voidCanvas = document.getElementById("void-canvas");
  const terrainEl = document.getElementById("hero-terrain");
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

  /* Build crisp volumetric ember & stardust ring radiating around the center emblem */
  const HERO_COUNT = window.innerWidth < 720 ? 680 : 1550;
  const heroParticles = [];

  function spawnHeroParticle(initial = false) {
    const angle = Math.random() * Math.PI * 2;
    const bias = Math.pow(Math.random(), 0.78);
    const radius = 0.09 + bias * 0.44;
    const col = PARTICLE_COLORS[Math.floor(Math.random() * PARTICLE_COLORS.length)];
    const isStreak = Math.random() < 0.06;
    const isHeroSpark = Math.random() < 0.14;
    return {
      angle,
      baseAngle: angle,
      radius,
      speed: (0.04 + Math.random() * 0.11) * (Math.random() < 0.25 ? -1 : 1),
      drift: 0.012 + Math.random() * 0.036,
      size: isStreak ? 1.0 + Math.random() * 0.8 : isHeroSpark ? 1.15 + Math.random() * 0.85 : 0.45 + Math.random() * 0.85,
      alpha: isHeroSpark ? 0.55 + Math.random() * 0.45 : 0.24 + Math.random() * 0.62,
      twinkleOffset: Math.random() * Math.PI * 2,
      twinkleSpeed: 1.0 + Math.random() * 2.8,
      z: 0.3 + Math.random() * 1.1,
      col,
      isStreak,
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

  /* Crisp bright core + tight halo sprite cache for sparkling embers */
  const sprites = PARTICLE_COLORS.map(([r, g, b]) => {
    const c = document.createElement("canvas");
    c.width = 24;
    c.height = 24;
    const gctx = c.getContext("2d");
    const grad = gctx.createRadialGradient(12, 12, 0, 12, 12, 12);
    grad.addColorStop(0, `rgba(255,252,244,1)`);
    grad.addColorStop(0.18, `rgba(${r},${g},${b},0.92)`);
    grad.addColorStop(0.45, `rgba(${r},${g},${b},0.28)`);
    grad.addColorStop(1, `rgba(${r},${g},${b},0)`);
    gctx.fillStyle = grad;
    gctx.fillRect(0, 0, 24, 24);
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
      const scale = 1.06 + heroProgress * 0.14;
      const tx = pointer.x * -14;
      const ty = pointer.y * -8 + heroProgress * 48;
      terrainEl.style.transform = `translate3d(${tx.toFixed(2)}px, ${ty.toFixed(2)}px, 0) scale(${scale.toFixed(4)})`;
    }

    if (!reducedMotion && emblemEl && heroProgress < 1.25) {
      const ex = pointer.x * 16;
      const ey = pointer.y * 10 - heroProgress * 72;
      const rx = pointer.y * -7;
      const ry = pointer.x * 9;
      const eScale = Math.max(0.86, 1 - heroProgress * 0.16);
      emblemEl.style.transform = `translate3d(${ex.toFixed(2)}px, ${ey.toFixed(2)}px, 0) perspective(1100px) rotateX(${rx.toFixed(2)}deg) rotateY(${ry.toFixed(2)}deg) scale(${eScale.toFixed(4)})`;
      emblemEl.style.opacity = String(Math.max(0, 1 - heroProgress * 1.15).toFixed(3));
    }

    /* Render volumetric particle vortex on hero */
    if (vx && heroProgress < 1.3) {
      const { ctx, w, h } = vx;
      ctx.clearRect(0, 0, w, h);

      const cx = w * 0.5 + pointer.x * 22;
      const cy = h * 0.47 + pointer.y * 14 - heroProgress * 60;
      const baseSpan = Math.min(w, h) * 0.86;
      const burst = 1 + Math.min(0.9, Math.abs(scrollVelocity) * 0.012 + heroProgress * 0.55);

      /* Seamless atmospheric corona centered behind the sculpted seal */
      const corona = ctx.createRadialGradient(cx, cy, baseSpan * 0.02, cx, cy, baseSpan * 0.44);
      corona.addColorStop(0, "rgba(246, 214, 152, 0.34)");
      corona.addColorStop(0.36, "rgba(222, 174, 114, 0.14)");
      corona.addColorStop(0.68, "rgba(154, 130, 168, 0.05)");
      corona.addColorStop(1, "rgba(0, 0, 0, 0)");
      ctx.globalCompositeOperation = "lighter";
      ctx.fillStyle = corona;
      ctx.fillRect(0, 0, w, h);

      for (let i = 0; i < heroParticles.length; i++) {
        const p = heroParticles[i];
        p.angle += p.speed * dt * (0.45 + p.z * 0.35);
        p.radius += p.drift * dt * 0.18;
        if (p.radius > 0.62) {
          p.radius = 0.08 + Math.random() * 0.08;
          p.angle = Math.random() * Math.PI * 2;
        }

        const r = p.radius * baseSpan * burst;
        const px = cx + Math.cos(p.angle) * r * (1.16 + 0.06 * Math.sin(t * 0.4 + p.twinkleOffset));
        const py = cy + Math.sin(p.angle) * r * 0.78;
        if (px < -30 || px > w + 30 || py < -30 || py > h + 30) continue;

        const twinkle = 0.62 + 0.38 * Math.sin(t * p.twinkleSpeed + p.twinkleOffset);
        const fadeEdge = p.radius < 0.12 ? (p.radius - 0.08) / 0.04 : p.radius > 0.46 ? (0.62 - p.radius) / 0.16 : 1;
        const alpha = Math.max(0, Math.min(1, p.alpha * twinkle * fadeEdge * (1 - heroProgress * 0.8)));
        if (alpha <= 0.02) continue;

        ctx.globalAlpha = alpha;
        if (p.isStreak) {
          const [cr, cg, cb] = p.col;
          const tail = 8 + Math.abs(scrollVelocity) * 0.25;
          const tx2 = px + Math.cos(p.angle) * tail;
          const ty2 = py + Math.sin(p.angle) * tail * 0.78;
          ctx.strokeStyle = `rgba(${cr},${cg},${cb},${alpha * 0.75})`;
          ctx.lineWidth = p.size * 0.6;
          ctx.beginPath();
          ctx.moveTo(px, py);
          ctx.lineTo(tx2, ty2);
          ctx.stroke();
        } else {
          const s = p.size * (2.2 + p.z * 1.45);
          ctx.drawImage(spriteFor(p.col), px - s, py - s, s * 2, s * 2);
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
