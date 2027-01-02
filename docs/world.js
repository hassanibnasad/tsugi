/**
 * TSUGI (次) v0.4.0 — Continuous Painterly 3D Scroll World
 * Zero-build Three.js / WebGL ES module inspired by lettra.dev.
 *
 * 5 seamless chapters driven by a single damped scroll scalar t ∈ [0, 1]:
 *   0.00 – 0.16  Autumn Hill (hero sky, flying maple leaves, frosted pills)
 *   0.16 – 0.36  Sky Ascent (curved 3D kintsugi maple leaf: "From every angle")
 *   0.36 – 0.60  Emerald Koi Pond (custom GLSL Voronoi caustics, koi, ripples)
 *   0.60 – 0.77  Autumn Shore ("Notes from the repo" deckle parchment & stones)
 *   0.77 – 1.00  CRT Scanlines & Lamp-Lit Retro Desk Pull-Back Finale
 */

import * as THREE from "./vendor/three.module.min.js";

/* ==========================================================================
   Verified Tsugi v0.4.0 Data (verbatim from repository sources)
   ========================================================================== */
const INSTALL_CMDS = [
  {
    badge: "PS",
    label: "PowerShell",
    cmd: "irm https://raw.githubusercontent.com/hassanibnasad/tsugi/main/install.ps1 | iex",
  },
  {
    badge: "sh",
    label: "macOS / Linux",
    cmd: "curl -fsSL https://raw.githubusercontent.com/hassanibnasad/tsugi/main/install.sh | sh",
  },
  {
    badge: "cmd",
    label: "Command Prompt",
    cmd: 'powershell -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/hassanibnasad/tsugi/main/install.ps1 | iex"',
  },
  {
    badge: "Scoop",
    label: "Scoop",
    cmd: "scoop bucket add tsugi https://github.com/hassanibnasad/tsugi; scoop install tsugi",
  },
  {
    badge: "Source",
    label: "Cargo",
    cmd: "git clone https://github.com/hassanibnasad/tsugi.git; cd tsugi; cargo build --release",
  },
];

const TERMINAL_SCENARIOS = {
  rebase: {
    cmd: 'tsugi fix "my rebase failed with conflicts"',
    lines: [
      ["tc-dim",  "[probe.rs · 7ms]     REBASE_IN_PROGRESS · conflicts=1 · dirty=2"],
      ["tc-dim",  "[daemon.rs]          llama-server warm (tsugi-1.5b-q8_0.gguf)"],
      ["tc-gold", "[engine.rs]          tsugi_plan.gbnf · risk=MUTATING_SAFE"],
      ["tc-gold", "[safety_vault.rs]    3-parent snapshot -> refs/tsugi/snapshots/20270103-r9a"],
      ["tc-cmd",  "  1/2  git stash push -u -m 'pre-rebase snapshot'"],
      ["tc-cmd",  "  2/2  git rebase origin/main"],
      ["tc-ok",   "✓ Rebase resolved cleanly. Zero files lost."],
    ],
    undo: [
      ["tc-gold", "$ tsugi undo"],
      ["tc-cmd",  "  restore HEAD, branch tips, dirty worktree & conflict op"],
      ["tc-ok",   "✓ Pre-fix state restored in 12ms."],
    ],
  },
  detached: {
    cmd: "tsugi fix",
    lines: [
      ["tc-dim",  "[probe.rs · 4ms]     DETACHED_HEAD @ 8f2c1a9 · 2 commits ahead"],
      ["tc-gold", "[tier0.rs · 1.4ms]   pattern hit: detached_head_with_commits"],
      ["tc-dim",  "[inference_router]   LLM skipped — instant deterministic rule"],
      ["tc-gold", "[safety_vault.rs]    snapshot -> refs/tsugi/snapshots/20270103-d2k"],
      ["tc-cmd",  "  1/1  git switch -c rescued/8f2c1a9"],
      ["tc-ok",   "✓ 2 commits anchored safely on rescued/8f2c1a9."],
    ],
    undo: [
      ["tc-gold", "$ tsugi undo"],
      ["tc-cmd",  "  git update-ref --no-deref HEAD 8f2c1a9"],
      ["tc-ok",   "✓ Restored detached HEAD 8f2c1a9."],
    ],
  },
  protected: {
    cmd: 'tsugi fix --yes "force push main"',
    lines: [
      ["tc-dim",  "[probe.rs · 5ms]     branch=main (protected) · diverged +1/-3"],
      ["tc-err",  "[guardrail.rs]       BLOCKED: force-push on protected 'main'"],
      ["tc-dim",  "                     locked: main, master, release/*"],
      ["tc-dim",  "                     feature --force -> --force-with-lease"],
      ["tc-gold", "  override           --yes --force-dangerous required"],
      ["tc-ok",   "✓ Zero mutations executed."],
    ],
    undo: [
      ["tc-dim", "$ tsugi undo"],
      ["tc-ok",  "Nothing to undo — halted pre-execution."],
    ],
  },
  lockfile: {
    cmd: 'tsugi fix "resolve Cargo.lock conflict"',
    lines: [
      ["tc-dim",  "[probe.rs · 6ms]     conflicts=1 · path=Cargo.lock"],
      ["tc-gold", "[conflict_facts.rs]  canonical lockfile matched (1 of 11)"],
      ["tc-dim",  "[merge_resolver]     deterministic regen — zero LLM tokens"],
      ["tc-gold", "[safety_vault.rs]    saved :1: base, :2: ours, :3: theirs"],
      ["tc-cmd",  "  1/2  git checkout --ours -- Cargo.lock"],
      ["tc-cmd",  "  2/2  cargo generate-lockfile"],
      ["tc-ok",   "✓ Cargo.lock regenerated cleanly. Verify passed."],
    ],
    undo: [
      ["tc-gold", "$ tsugi undo"],
      ["tc-cmd",  "  restore unmerged index stages (:1:, :2:, :3:)"],
      ["tc-ok",   "✓ Exact conflict state restored."],
    ],
  },
  split: {
    cmd: "tsugi split --dry-run",
    lines: [
      ["tc-dim",  "[probe.rs · 6ms]     modified=5 · untracked=1 · scratch=1"],
      ["tc-gold", "[split_inference]    tsugi_split.gbnf · 2 atomic clusters"],
      ["tc-cmd",  "  Cluster 1: feat(parser): handle empty header edge case"],
      ["tc-dim",  "    src/parser.rs · tests/parser_edge.rs"],
      ["tc-cmd",  "  Cluster 2: docs(readme): add cmd one-line installer"],
      ["tc-dim",  "    README.md"],
      ["tc-ok",   "✓ Scratch debug.log left unstaged."],
    ],
    undo: [
      ["tc-dim", "$ tsugi undo"],
      ["tc-ok",  "Nothing to undo — --dry-run modifies zero files."],
    ],
  },
};

/* ==========================================================================
   Math & PRNG Helpers
   ========================================================================== */
const clamp = (v, lo, hi) => Math.max(lo, Math.min(hi, v));
const lerp = (a, b, t) => a + (b - a) * t;
const smoothstep = (e0, e1, x) => {
  const t = clamp((x - e0) / (e1 - e0), 0, 1);
  return t * t * (3 - 2 * t);
};
const easeInOutCubic = (t) =>
  t < 0.5 ? 4 * t * t * t : 1 - Math.pow(-2 * t + 2, 3) / 2;

function mulberry32(seed) {
  let a = seed >>> 0;
  return () => {
    a |= 0;
    a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/* ==========================================================================
   UI Wiring (Runs even if WebGL fails)
   ========================================================================== */
const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
const toastEl = document.getElementById("toast");
let toastTimer = null;

function showToast(msg) {
  if (!toastEl) return;
  toastEl.textContent = msg;
  toastEl.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => {
    toastEl.hidden = true;
  }, 1900);
}

async function copyText(text, btn) {
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    const ta = document.createElement("textarea");
    ta.value = text;
    ta.style.position = "fixed";
    ta.style.opacity = "0";
    document.body.appendChild(ta);
    ta.select();
    document.execCommand("copy");
    ta.remove();
  }
  if (btn) {
    btn.classList.add("is-copied");
    setTimeout(() => btn.classList.remove("is-copied"), 1300);
  }
  showToast("Copied to clipboard");
}

/* Install CLI OS cycle & copy */
let installIdx = 0;
const cliOsBtn = document.getElementById("cli-os-btn");
const cliCodeEl = document.getElementById("cli-code");
const cliCopyBtn = document.getElementById("cli-copy-btn");

function setInstall(idx) {
  installIdx = (idx + INSTALL_CMDS.length) % INSTALL_CMDS.length;
  const item = INSTALL_CMDS[installIdx];
  if (cliOsBtn) {
    cliOsBtn.textContent = item.badge;
    cliOsBtn.title = `Switch installer (current: ${item.label})`;
  }
  if (cliCodeEl) cliCodeEl.textContent = item.cmd;
}

cliOsBtn?.addEventListener("click", () => setInstall(installIdx + 1));
cliCopyBtn?.addEventListener("click", () => copyText(INSTALL_CMDS[installIdx].cmd, cliCopyBtn));

document.getElementById("m-sha-copy")?.addEventListener("click", (e) => {
  const val = document.getElementById("m-sha-val")?.textContent?.trim();
  if (val) copyText(val, e.currentTarget);
});

/* Modals */
let activeModal = null;
function openModal(name) {
  const el = document.getElementById(`modal-${name}`);
  if (!el) return;
  closeModal();
  el.hidden = false;
  activeModal = el;
  document.body.classList.add("modal-open");
  el.querySelector(".modal-close")?.focus();
}

function closeModal() {
  if (!activeModal) return;
  activeModal.hidden = true;
  activeModal = null;
  document.body.classList.remove("modal-open");
}

document.querySelectorAll("[data-open-modal]").forEach((btn) => {
  btn.addEventListener("click", () => openModal(btn.dataset.openModal));
});
document.querySelectorAll("[data-close-modal]").forEach((el) => {
  el.addEventListener("click", closeModal);
});
window.addEventListener("keydown", (e) => {
  if (e.key === "Escape") closeModal();
});

/* Terminal Simulator inside #modal-terminal */
let activeScenario = "rebase";
const tCmdEl = document.getElementById("t-cmd");
const tOutEl = document.getElementById("t-out");

function renderTermLines(lines) {
  if (!tOutEl) return;
  tOutEl.textContent = "";
  for (const [cls, text] of lines) {
    const span = document.createElement("span");
    span.className = cls;
    span.textContent = text;
    tOutEl.appendChild(span);
  }
}

function selectScenario(key) {
  const sc = TERMINAL_SCENARIOS[key];
  if (!sc) return;
  activeScenario = key;
  document.querySelectorAll(".t-tab").forEach((b) => {
    const on = b.dataset.tsc === key;
    b.classList.toggle("is-active", on);
    b.setAttribute("aria-selected", String(on));
  });
  if (tCmdEl) tCmdEl.textContent = sc.cmd;
  renderTermLines(sc.lines);
}

document.querySelectorAll(".t-tab").forEach((b) => {
  b.addEventListener("click", () => selectScenario(b.dataset.tsc));
});
document.getElementById("t-undo-btn")?.addEventListener("click", () => {
  if (tCmdEl) tCmdEl.textContent = "tsugi undo";
  renderTermLines(TERMINAL_SCENARIOS[activeScenario].undo);
});
selectScenario("rebase");

/* Scroll Navigation */
const scrollTrack = document.getElementById("scroll-track");
function maxScrollY() {
  return Math.max(1, (scrollTrack?.offsetHeight || document.documentElement.scrollHeight) - window.innerHeight);
}
function jumpToT(t) {
  window.scrollTo({
    top: clamp(t, 0, 1) * maxScrollY(),
    behavior: reducedMotion ? "auto" : "smooth",
  });
}

document.getElementById("nav-home")?.addEventListener("click", () => jumpToT(0));
document.getElementById("scroll-pill")?.addEventListener("click", () => jumpToT(0.26));
document.querySelectorAll(".cdot[data-jump-t]").forEach((dot) => {
  dot.addEventListener("click", () => jumpToT(parseFloat(dot.dataset.jumpT)));
});

/* UI Elements Choreographed by smoothT */
const glassNav = document.getElementById("glass-nav");
const chapterDots = Array.from(document.querySelectorAll(".cdot"));
const heroOverlay = document.getElementById("hero-overlay");
const heroContent = heroOverlay?.querySelector(".hero-content");
const cliPillWrap = document.getElementById("cli-pill-wrap");
const scrollPill = document.getElementById("scroll-pill");
const rmSky = document.getElementById("rm-sky");
const rmPond = document.getElementById("rm-pond");
const rmShore = document.getElementById("rm-shore");
const rmDesk = document.getElementById("rm-desk");
const finaleBrand = document.getElementById("finale-brand");

let heroAnchorDx = 0;
let heroAnchorDy = 0;
function measureCliAnchor() {
  if (!heroContent || !cliPillWrap) return;
  if (window.innerWidth <= 820) {
    // On mobile, place CLI pill slightly above the Scroll Down button at t=0
    heroAnchorDx = 0;
    heroAnchorDy = -56;
    return;
  }
  const rect = heroContent.getBoundingClientRect();
  const pillWidth = Math.min(cliPillWrap.getBoundingClientRect().width || 560, window.innerWidth - 48);
  const desiredCenterX = rect.left + rect.width * 0.5;
  const maxCenterX = window.innerWidth - 28 - pillWidth * 0.5;
  const targetCenterX = Math.min(desiredCenterX, maxCenterX);
  const targetBottom = window.innerHeight - (rect.bottom + 72);
  heroAnchorDx = targetCenterX - window.innerWidth * 0.5;
  heroAnchorDy = 24 - targetBottom; // negative moves UP
}
measureCliAnchor();

function setPillVisible(el, vis, alpha) {
  if (!el) return;
  if (vis) {
    el.hidden = false;
    el.style.opacity = alpha.toFixed(3);
    el.style.pointerEvents = alpha > 0.2 ? "auto" : "none";
  } else {
    el.hidden = true;
    el.style.opacity = "0";
    el.style.pointerEvents = "none";
  }
}

function updateUI(t) {
  // Nav dark switch after opening sky
  glassNav?.classList.toggle("is-dark", t > 0.11);

  // Active chapter dot
  const idx =
    t < 0.16 ? 0 : t < 0.36 ? 1 : t < 0.60 ? 2 : t < 0.77 ? 3 : 4;
  chapterDots.forEach((d, i) => d.classList.toggle("is-active", i === idx));

  // Hero fade out
  if (heroOverlay) {
    const hAlpha = 1 - smoothstep(0.015, 0.11, t);
    heroOverlay.style.opacity = hAlpha.toFixed(3);
    heroOverlay.style.visibility = hAlpha <= 0.01 ? "hidden" : "visible";
  }

  // CLI pill glides seamlessly from right under hero copy down to pinned bottom-center
  if (cliPillWrap) {
    const move = easeInOutCubic(smoothstep(0.0, 0.125, t));
    const dx = lerp(heroAnchorDx, 0, move);
    const dy = lerp(heroAnchorDy, 0, move);
    cliPillWrap.style.transform = `translate3d(calc(-50% + ${dx.toFixed(1)}px), ${dy.toFixed(1)}px, 0)`;
  }

  // Scroll down pill fades out swiftly
  if (scrollPill) {
    const sAlpha = 1 - smoothstep(0.0, 0.06, t);
    scrollPill.style.opacity = sAlpha.toFixed(3);
    scrollPill.style.pointerEvents = sAlpha > 0.2 ? "auto" : "none";
  }

  // Floating "+ Read More" pills per chapter
  const skyA = smoothstep(0.18, 0.22, t) * (1 - smoothstep(0.31, 0.35, t));
  setPillVisible(rmSky, skyA > 0.02, skyA);

  const pondA = smoothstep(0.41, 0.45, t) * (1 - smoothstep(0.55, 0.59, t));
  setPillVisible(rmPond, pondA > 0.02, pondA);

  const shoreA = smoothstep(0.625, 0.665, t) * (1 - smoothstep(0.735, 0.765, t));
  setPillVisible(rmShore, shoreA > 0.02, shoreA);

  const deskA = smoothstep(0.895, 0.935, t);
  setPillVisible(rmDesk, deskA > 0.02, deskA);

  // Finale brand wordmark peeking cleanly at bottom
  finaleBrand?.classList.toggle("is-visible", t > 0.93);
}

/* ==========================================================================
   Procedural Painterly CanvasTexture Generators
   ========================================================================== */

/** Paints an organic serrated Japanese maple/autumn leaf silhouette path */
function drawMaplePath(ctx, cx, cy, r) {
  const lobes = [
    [-0.14, 0.92],  // base left
    [-0.58, 0.72],  [-0.42, 0.44],
    [-0.96, 0.28],  [-0.78, 0.08], [-0.92, -0.08], [-0.50, -0.04],
    [-0.64, -0.58], [-0.36, -0.44], [-0.28, -0.66], [-0.14, -0.34],
    [0.0, -1.0],    // central apex
    [0.14, -0.34],  [0.28, -0.66], [0.36, -0.44], [0.64, -0.58],
    [0.50, -0.04],  [0.92, -0.08], [0.78, 0.08],  [0.96, 0.28],
    [0.42, 0.44],   [0.58, 0.72],
    [0.14, 0.92],
  ];
  ctx.beginPath();
  ctx.moveTo(cx, cy + r * 0.56);
  for (let i = 0; i < lobes.length; i++) {
    const [lx, ly] = lobes[i];
    const px = cx + lx * r * 0.92;
    const py = cy + ly * r * 0.88 - r * 0.08;
    if (i === 0) ctx.lineTo(px, py);
    else {
      const [plx, ply] = lobes[i - 1];
      const mx = cx + (plx + lx) * 0.5 * r * 0.92;
      const my = cy + (ply + ly) * 0.5 * r * 0.88 - r * 0.08;
      ctx.quadraticCurveTo(mx, my, px, py);
    }
  }
  ctx.closePath();
}

/** Paints an elongated painterly cherry/beech autumn leaf (used for hero leaf so text sits crisply!) */
function drawBroadLeafPath(ctx, w, h) {
  ctx.beginPath();
  ctx.moveTo(w * 0.14, h * 0.80);
  ctx.bezierCurveTo(w * 0.08, h * 0.52, w * 0.28, h * 0.22, w * 0.86, h * 0.14);
  ctx.bezierCurveTo(w * 0.78, h * 0.56, w * 0.52, h * 0.86, w * 0.14, h * 0.80);
  ctx.closePath();
}

/** Hero Leaf Texture — crisp cream serif "From every angle" over sunlit vermilion-gold leaf */
function drawHeroLeafCanvas(c) {
  const size = c.width;
  const ctx = c.getContext("2d");

  ctx.clearRect(0, 0, size, size);

  // Tapered curved stem bottom-left
  ctx.strokeStyle = "#5c1b0c";
  ctx.lineWidth = 14;
  ctx.lineCap = "round";
  ctx.beginPath();
  ctx.moveTo(size * 0.04, size * 0.87);
  ctx.quadraticCurveTo(size * 0.10, size * 0.83, size * 0.17, size * 0.77);
  ctx.stroke();

  // Outer slight serrated painterly silhouette
  ctx.save();
  ctx.beginPath();
  const pts = [
    [0.14, 0.79],
    [0.11, 0.69], [0.14, 0.62], [0.12, 0.53], [0.18, 0.45],
    [0.17, 0.37], [0.27, 0.31], [0.30, 0.23], [0.43, 0.20],
    [0.52, 0.15], [0.64, 0.15], [0.74, 0.12], [0.87, 0.13],
    [0.84, 0.27], [0.82, 0.38], [0.76, 0.50], [0.72, 0.62],
    [0.62, 0.71], [0.51, 0.79], [0.38, 0.83], [0.25, 0.82],
  ];
  ctx.moveTo(pts[0][0] * size, pts[0][1] * size);
  for (let i = 1; i < pts.length; i++) {
    const prev = pts[i - 1];
    const curr = pts[i];
    const mx = ((prev[0] + curr[0]) * 0.5) * size;
    const my = ((prev[1] + curr[1]) * 0.5) * size;
    ctx.quadraticCurveTo(prev[0] * size, prev[1] * size, mx, my);
  }
  ctx.closePath();

  const grad = ctx.createLinearGradient(size * 0.18, size * 0.16, size * 0.78, size * 0.82);
  grad.addColorStop(0.0, "#ff9d22");
  grad.addColorStop(0.32, "#f05a1b");
  grad.addColorStop(0.68, "#cb2c17");
  grad.addColorStop(1.0, "#8f190e");
  ctx.fillStyle = grad;
  ctx.fill();
  ctx.clip();

  // Warm painterly blotches & sunlit golden top edge
  const rand = mulberry32(4201);
  for (let i = 0; i < 65; i++) {
    const x = (0.14 + rand() * 0.74) * size;
    const y = (0.14 + rand() * 0.70) * size;
    const rad = 28 + rand() * 90;
    const g = ctx.createRadialGradient(x, y, 0, x, y, rad);
    if (rand() > 0.45) {
      g.addColorStop(0, "rgba(255, 196, 62, 0.24)");
      g.addColorStop(1, "rgba(255, 196, 62, 0)");
    } else {
      g.addColorStop(0, "rgba(122, 16, 12, 0.24)");
      g.addColorStop(1, "rgba(122, 16, 12, 0)");
    }
    ctx.fillStyle = g;
    ctx.beginPath();
    ctx.arc(x, y, rad, 0, Math.PI * 2);
    ctx.fill();
  }

  // Subtle dark crimson specks for hand-painted paper grain
  for (let i = 0; i < 180; i++) {
    ctx.fillStyle = `rgba(92, 14, 10, ${(0.08 + rand() * 0.22).toFixed(2)})`;
    ctx.beginPath();
    ctx.arc((0.12 + rand() * 0.75) * size, (0.12 + rand() * 0.72) * size, 1.5 + rand() * 4.5, 0, Math.PI * 2);
    ctx.fill();
  }

  // Kintsugi gold central midrib & delicate branching veins
  ctx.strokeStyle = "rgba(246, 206, 98, 0.88)";
  ctx.lineWidth = 6.5;
  ctx.lineCap = "round";
  ctx.beginPath();
  ctx.moveTo(size * 0.14, size * 0.79);
  ctx.quadraticCurveTo(size * 0.45, size * 0.48, size * 0.86, size * 0.14);
  ctx.stroke();

  ctx.strokeStyle = "rgba(255, 202, 104, 0.36)";
  ctx.lineWidth = 3;
  for (let t = 0.24; t < 0.88; t += 0.11) {
    const px = lerp(0.14, 0.86, t) * size;
    const py = lerp(0.79, 0.14, t) * size;
    const len = Math.sin(t * Math.PI) * 210;
    ctx.beginPath();
    ctx.moveTo(px, py);
    ctx.quadraticCurveTo(px - len * 0.45, py - len * 0.35, px - len * 0.85, py - len * 0.65);
    ctx.stroke();
    ctx.beginPath();
    ctx.moveTo(px, py);
    ctx.quadraticCurveTo(px + len * 0.48, py + len * 0.22, px + len * 0.82, py + len * 0.12);
    ctx.stroke();
  }
  ctx.restore();

  // Warm rim outline
  ctx.strokeStyle = "rgba(255, 210, 128, 0.35)";
  ctx.lineWidth = 3;
  ctx.stroke();

  // Crisp editorial typography baked straight onto the 3D leaf surface
  ctx.save();
  ctx.translate(size * 0.50, size * 0.47);
  ctx.rotate(-0.18);
  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  ctx.shadowColor = "rgba(92, 12, 8, 0.45)";
  ctx.shadowBlur = 16;
  ctx.shadowOffsetY = 4;
  ctx.fillStyle = "#fffaf0";
  ctx.font = '600 94px "Instrument Serif", Georgia, serif';
  ctx.fillText("From every", 0, -40);
  ctx.fillText("angle", 0, 50);

  ctx.shadowBlur = 8;
  ctx.font = '500 22px "JetBrains Mono", monospace';
  ctx.fillStyle = "rgba(255, 240, 198, 0.92)";
  ctx.fillText("libgit2 <10ms · Tier-0 <2ms", 0, 122);
  ctx.restore();
}

function createHeroLeafTexture() {
  const c = document.createElement("canvas");
  c.width = 1024;
  c.height = 1024;
  drawHeroLeafCanvas(c);
  const tex = new THREE.CanvasTexture(c);
  tex.colorSpace = THREE.SRGBColorSpace;
  tex.anisotropy = 8;
  return { canvas: c, texture: tex };
}

/** Small scattered autumn maple leaf texture (multiple fiery hues) */
function createMapleLeafTexture(primary, secondary, seed) {
  const c = document.createElement("canvas");
  c.width = 256;
  c.height = 256;
  const ctx = c.getContext("2d");
  const rand = mulberry32(seed);

  drawMaplePath(ctx, 128, 128, 108);
  const g = ctx.createLinearGradient(40, 20, 210, 230);
  g.addColorStop(0, primary);
  g.addColorStop(1, secondary);
  ctx.fillStyle = g;
  ctx.fill();

  ctx.save();
  ctx.clip();
  for (let i = 0; i < 16; i++) {
    ctx.fillStyle = rand() > 0.5 ? "rgba(255,214,96,0.2)" : "rgba(90,14,10,0.22)";
    ctx.beginPath();
    ctx.arc(rand() * 256, rand() * 256, 12 + rand() * 28, 0, Math.PI * 2);
    ctx.fill();
  }
  ctx.restore();

  // Veins
  ctx.strokeStyle = "rgba(255,220,130,0.5)";
  ctx.lineWidth = 2.5;
  ctx.beginPath();
  ctx.moveTo(128, 224);
  ctx.lineTo(128, 36);
  ctx.moveTo(128, 152);
  ctx.lineTo(54, 100);
  ctx.moveTo(128, 152);
  ctx.lineTo(202, 100);
  ctx.moveTo(128, 178);
  ctx.lineTo(74, 190);
  ctx.moveTo(128, 178);
  ctx.lineTo(182, 190);
  ctx.stroke();

  // Stem
  ctx.strokeStyle = "#4d1a0d";
  ctx.lineWidth = 5;
  ctx.beginPath();
  ctx.moveTo(128, 218);
  ctx.lineTo(128, 248);
  ctx.stroke();

  const tex = new THREE.CanvasTexture(c);
  tex.colorSpace = THREE.SRGBColorSpace;
  return tex;
}

/** 5-petal floating white plum blossom texture */
function createBlossomTexture() {
  const c = document.createElement("canvas");
  c.width = 256;
  c.height = 256;
  const ctx = c.getContext("2d");

  ctx.save();
  ctx.translate(128, 128);
  for (let i = 0; i < 5; i++) {
    ctx.save();
    ctx.rotate((i * Math.PI * 2) / 5 - Math.PI / 2);
    const g = ctx.createRadialGradient(0, -52, 6, 0, -52, 54);
    g.addColorStop(0, "#fffdf8");
    g.addColorStop(0.75, "#f7f1e1");
    g.addColorStop(1, "#e8d9bd");
    ctx.fillStyle = g;
    ctx.beginPath();
    ctx.ellipse(0, -56, 36, 46, 0, 0, Math.PI * 2);
    ctx.fill();
    ctx.restore();
  }
  // Golden center stamens
  ctx.fillStyle = "#e39d34";
  ctx.beginPath();
  ctx.arc(0, 0, 18, 0, Math.PI * 2);
  ctx.fill();
  for (let i = 0; i < 10; i++) {
    const a = (i / 10) * Math.PI * 2;
    ctx.fillStyle = "#fff4c6";
    ctx.beginPath();
    ctx.arc(Math.cos(a) * 24, Math.sin(a) * 24, 4.5, 0, Math.PI * 2);
    ctx.fill();
  }
  ctx.restore();

  const tex = new THREE.CanvasTexture(c);
  tex.colorSpace = THREE.SRGBColorSpace;
  return tex;
}

/** Submerged pond headline texture — sampled inside GLSL caustics shader */
function drawSubmergedTextCanvas(c) {
  const ctx = c.getContext("2d");
  ctx.clearRect(0, 0, c.width, c.height);

  ctx.textAlign = "left";
  ctx.textBaseline = "middle";
  ctx.fillStyle = "#76e4bd";
  ctx.shadowColor = "rgba(3, 38, 30, 0.55)";
  ctx.shadowBlur = 18;
  ctx.font = '400 205px "Instrument Serif", Georgia, serif';
  ctx.fillText("Make it", 42, 168);
  ctx.fillText("safe.", 42, 344);
}

function createSubmergedTextTexture() {
  const c = document.createElement("canvas");
  c.width = 1024;
  c.height = 512;
  drawSubmergedTextCanvas(c);
  const tex = new THREE.CanvasTexture(c);
  tex.colorSpace = THREE.SRGBColorSpace;
  return { canvas: c, texture: tex };
}

/** Koi fish painted back texture */
function createKoiTexture(baseColor, spotColors, seed) {
  const c = document.createElement("canvas");
  c.width = 256;
  c.height = 128;
  const ctx = c.getContext("2d");
  const rand = mulberry32(seed);
  ctx.fillStyle = baseColor;
  ctx.fillRect(0, 0, 256, 128);

  for (const col of spotColors) {
    for (let i = 0; i < 4; i++) {
      ctx.fillStyle = col;
      ctx.beginPath();
      ctx.ellipse(
        35 + rand() * 175,
        24 + rand() * 80,
        18 + rand() * 34,
        14 + rand() * 24,
        rand() * Math.PI,
        0,
        Math.PI * 2
      );
      ctx.fill();
    }
  }
  const tex = new THREE.CanvasTexture(c);
  tex.colorSpace = THREE.SRGBColorSpace;
  return tex;
}

/** Hand-painted autumn shore bank (left caustic emerald shallows -> warm mossy earth -> red leaves) */
function createShoreBankTexture() {
  const w = 1920;
  const h = 1080;
  const c = document.createElement("canvas");
  c.width = w;
  c.height = h;
  const ctx = c.getContext("2d");
  const rand = mulberry32(9901);

  // Rich autumn soil base on right 75%
  const soilGrad = ctx.createLinearGradient(0, 0, w, h);
  soilGrad.addColorStop(0.0, "#70854a");
  soilGrad.addColorStop(0.32, "#9a5d22");
  soilGrad.addColorStop(0.68, "#7b3912");
  soilGrad.addColorStop(1.0, "#5e280d");
  ctx.fillStyle = soilGrad;
  ctx.fillRect(0, 0, w, h);

  // Soft mossy soil brush strokes
  for (let i = 0; i < 420; i++) {
    const x = rand() * w;
    const y = rand() * h;
    const rx = 30 + rand() * 120;
    const ry = 20 + rand() * 70;
    ctx.fillStyle =
      rand() > 0.5
        ? `rgba(184, 102, 34, ${(0.06 + rand() * 0.14).toFixed(2)})`
        : `rgba(82, 36, 12, ${(0.08 + rand() * 0.16).toFixed(2)})`;
    ctx.beginPath();
    ctx.ellipse(x, y, rx, ry, rand() * Math.PI, 0, Math.PI * 2);
    ctx.fill();
  }

  // Organic meandering shoreline curve on the left third
  function drawShoreEdge(offsetX, fill) {
    ctx.fillStyle = fill;
    ctx.beginPath();
    ctx.moveTo(0, 0);
    for (let y = 0; y <= h; y += 20) {
      const wave =
        Math.sin(y * 0.0052) * 78 +
        Math.sin(y * 0.013 + 1.2) * 34 +
        Math.cos(y * 0.0029) * 55;
      ctx.lineTo(w * 0.27 + offsetX + wave, y);
    }
    ctx.lineTo(0, h);
    ctx.closePath();
    ctx.fill();
  }

  // Sandy wet rim
  drawShoreEdge(44, "#b8a87e");
  drawShoreEdge(12, "#8db486");
  // Shallow sunlit emerald-lime water shelf
  drawShoreEdge(-12, "#2f7b5b");
  drawShoreEdge(-66, "#145b47");

  // Shallow organic caustic shimmer painted along the water shelf
  ctx.save();
  ctx.globalAlpha = 0.24;
  ctx.strokeStyle = "#dff7ab";
  ctx.lineCap = "round";
  for (let i = 0; i < 36; i++) {
    ctx.lineWidth = 2 + rand() * 3.5;
    const x0 = rand() * w * 0.22;
    const y0 = rand() * h;
    ctx.beginPath();
    ctx.moveTo(x0, y0);
    for (let s = 1; s <= 4; s++) {
      ctx.quadraticCurveTo(
        x0 + (rand() - 0.5) * 68,
        y0 + s * 36 - 18,
        x0 + Math.sin(s + i) * 28,
        y0 + s * 36
      );
    }
    ctx.stroke();
  }
  ctx.restore();

  // Dense painted carpet of fallen autumn maple leaves on the right half
  const leafColors = [
    ["#e83a1d", "#9c190f"],
    ["#f2701f", "#b83010"],
    ["#f7b32b", "#cf6e14"],
    ["#c62319", "#78110c"],
    ["#ff8a24", "#c44714"],
  ];
  for (let i = 0; i < 340; i++) {
    const rightBias = 0.42 + Math.pow(rand(), 0.7) * 0.62;
    const lx = rightBias * w;
    const ly = rand() * h;
    const size = 28 + rand() * 54;
    const [p, s] = leafColors[Math.floor(rand() * leafColors.length)];
    ctx.save();
    ctx.translate(lx, ly);
    ctx.rotate(rand() * Math.PI * 2);
    ctx.globalAlpha = 0.68 + rand() * 0.3;
    ctx.fillStyle = "rgba(38, 16, 6, 0.28)";
    drawMaplePath(ctx, 5, 7, size);
    ctx.fill();
    const lg = ctx.createLinearGradient(-size, -size, size, size);
    lg.addColorStop(0, p);
    lg.addColorStop(1, s);
    ctx.fillStyle = lg;
    drawMaplePath(ctx, 0, 0, size);
    ctx.fill();
    ctx.restore();
  }

  // Painted sunlit green/amber grass tufts along the middle bank
  for (let i = 0; i < 58; i++) {
    const gx = w * (0.29 + rand() * 0.68);
    const gy = rand() * h;
    const blades = 5 + Math.floor(rand() * 5);
    for (let b = 0; b < blades; b++) {
      const ang = -Math.PI / 2 + (rand() - 0.5) * 1.1;
      const len = 30 + rand() * 52;
      ctx.strokeStyle = rand() > 0.45 ? "#7a9e3b" : "#cf7d24";
      ctx.lineWidth = 3 + rand() * 2;
      ctx.lineCap = "round";
      ctx.beginPath();
      ctx.moveTo(gx, gy);
      ctx.quadraticCurveTo(
        gx + Math.cos(ang) * len * 0.5,
        gy + Math.sin(ang) * len * 0.5 - 12,
        gx + Math.cos(ang) * len,
        gy + Math.sin(ang) * len
      );
      ctx.stroke();
    }
  }

  const tex = new THREE.CanvasTexture(c);
  tex.colorSpace = THREE.SRGBColorSpace;
  tex.anisotropy = 8;
  return tex;
}

/** Deckle-edged aged parchment sheet: "Notes from the repo" with verified Tsugi v0.4.0 facts */
function drawParchmentCanvas(c) {
  const w = c.width;
  const h = c.height;
  const ctx = c.getContext("2d");
  const rand = mulberry32(1337);

  ctx.clearRect(0, 0, w, h);

  // Organic torn deckle edges
  ctx.beginPath();
  const margin = 44;
  const step = 28;
  for (let x = margin; x <= w - margin; x += step) {
    const y = margin + (rand() - 0.5) * 14;
    if (x === margin) ctx.moveTo(x, y);
    else ctx.lineTo(x, y);
  }
  for (let y = margin; y <= h - margin; y += step) {
    ctx.lineTo(w - margin + (rand() - 0.5) * 18, y);
  }
  for (let x = w - margin; x >= margin; x -= step) {
    ctx.lineTo(x, h - margin + (rand() - 0.5) * 16);
  }
  for (let y = h - margin; y >= margin; y -= step) {
    ctx.lineTo(margin + (rand() - 0.5) * 16, y);
  }
  ctx.closePath();

  const paperGrad = ctx.createLinearGradient(0, 0, w, h);
  paperGrad.addColorStop(0.0, "#faf1d6");
  paperGrad.addColorStop(0.45, "#f2e1ba");
  paperGrad.addColorStop(0.85, "#e7cd9c");
  paperGrad.addColorStop(1.0, "#f5e6c4");
  ctx.fillStyle = paperGrad;
  ctx.fill();

  ctx.save();
  ctx.clip();

  // Warm tea-stain watercolor washes
  for (let i = 0; i < 24; i++) {
    const x = rand() * w;
    const y = rand() * h;
    const r = 90 + rand() * 240;
    const rg = ctx.createRadialGradient(x, y, 0, x, y, r);
    rg.addColorStop(0, "rgba(182, 134, 72, 0.14)");
    rg.addColorStop(1, "rgba(182, 134, 72, 0)");
    ctx.fillStyle = rg;
    ctx.beginPath();
    ctx.arc(x, y, r, 0, Math.PI * 2);
    ctx.fill();
  }

  // Faint botanical maple leaf + 次 watermark sketch on right lower side
  ctx.save();
  ctx.translate(w * 0.72, h * 0.64);
  ctx.rotate(0.28);
  ctx.globalAlpha = 0.13;
  ctx.strokeStyle = "#5c3d22";
  ctx.lineWidth = 4;
  drawMaplePath(ctx, 0, 0, 175);
  ctx.stroke();
  ctx.font = '400 130px "Instrument Serif", Georgia, serif';
  ctx.fillStyle = "#5c3d22";
  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  ctx.fillText("次", -12, 12);
  ctx.restore();

  // Crisp ink header & field notes
  const left = 112;
  ctx.fillStyle = "#261b12";
  ctx.textAlign = "left";
  ctx.font = '400 76px "Instrument Serif", Georgia, serif';
  ctx.fillText("Notes from the repo", left, 186);

  ctx.font = 'italic 30px "Instrument Serif", Georgia, serif';
  ctx.fillStyle = "#57402c";
  ctx.fillText("Tsugi v0.4.0  ·  Apache-2.0  ·  Local-first Rust", left, 240);

  // Subtle horizontal ink rule
  ctx.strokeStyle = "rgba(62, 42, 24, 0.28)";
  ctx.lineWidth = 2;
  ctx.beginPath();
  ctx.moveTo(left, 272);
  ctx.lineTo(w - 120, 272);
  ctx.stroke();

  const bodyFont = '400 33px Georgia, "Times New Roman", serif';
  ctx.font = bodyFont;
  ctx.fillStyle = "#2c1f14";

  function drawWrapped(lines, startY, lineH) {
    lines.forEach((line, i) => ctx.fillText(line, left, startY + i * lineH));
    return startY + lines.length * lineH;
  }

  let y = 342;
  y = drawWrapped(
    [
      "Before any AI model wakes, vendored libgit2",
      "scans .git/ in <10ms. Eighty-plus Tier-0 rules",
      "resolve detached HEADs, stashes, and 11",
      "canonical lockfiles in under 2ms — offline.",
    ],
    y,
    50
  );

  y += 38;
  ctx.font = '600 35px Georgia, "Times New Roman", serif';
  ctx.fillStyle = "#1c130b";
  ctx.fillText("200 held-out scenarios  ·  seed=9999", left, y);
  y += 50;

  // Crisp scorecard block
  ctx.font = '500 28px "JetBrains Mono", monospace';
  ctx.fillStyle = "#2c1f14";
  ctx.fillText("Overall Pass .......... 100.0%", left, y); y += 44;
  ctx.fillText("Data Loss Gate ........   0.0%", left, y); y += 44;
  ctx.fillText("Curated OOD Suite .....  93.3% (28/30)", left, y); y += 64;

  ctx.font = bodyFont;
  ctx.fillStyle = "#2c1f14";
  y = drawWrapped(
    [
      "Every mutating plan pins a 3-parent snapshot",
      "under refs/tsugi/snapshots/ with a SQLite",
      "ledger, so tsugi undo restores your exact",
      "HEAD, index tree, and untracked files.",
    ],
    y,
    50
  );

  y += 42;
  ctx.font = '500 24px "JetBrains Mono", monospace';
  ctx.fillStyle = "#5c4128";
  ctx.fillText("tsugi-1.5b-q8_0.gguf (~1.65 GB)", left, y);
  y += 38;
  ctx.font = '400 21px "JetBrains Mono", monospace';
  ctx.fillText("SHA-256: e2c8420327b1bc69…481dd1c806821", left, y);

  // Subtle edge vignette shading inside parchment
  const ev = ctx.createRadialGradient(w * 0.5, h * 0.5, w * 0.25, w * 0.5, h * 0.5, w * 0.72);
  ev.addColorStop(0, "rgba(120, 82, 42, 0)");
  ev.addColorStop(1, "rgba(120, 82, 42, 0.22)");
  ctx.fillStyle = ev;
  ctx.fillRect(0, 0, w, h);

  ctx.restore();

  // Delicate outer paper rim highlight
  ctx.strokeStyle = "rgba(130, 92, 48, 0.24)";
  ctx.lineWidth = 3;
  ctx.stroke();
}

function createParchmentTexture() {
  const c = document.createElement("canvas");
  c.width = 1024;
  c.height = 1280;
  drawParchmentCanvas(c);
  const tex = new THREE.CanvasTexture(c);
  tex.colorSpace = THREE.SRGBColorSpace;
  tex.anisotropy = 8;
  return { canvas: c, texture: tex };
}

/** Weathered granite/moss rock texture */
function createRockTexture(seed) {
  const c = document.createElement("canvas");
  c.width = 256;
  c.height = 256;
  const ctx = c.getContext("2d");
  const rand = mulberry32(seed);
  ctx.fillStyle = "#a3a49d";
  ctx.fillRect(0, 0, 256, 256);

  for (let i = 0; i < 65; i++) {
    const x = rand() * 256;
    const y = rand() * 256;
    const r = 10 + rand() * 44;
    ctx.fillStyle =
      rand() > 0.7
        ? "rgba(116, 128, 92, 0.34)"
        : rand() > 0.4
          ? "rgba(218, 220, 212, 0.28)"
          : "rgba(96, 98, 94, 0.32)";
    ctx.beginPath();
    ctx.arc(x, y, r, 0, Math.PI * 2);
    ctx.fill();
  }
  const tex = new THREE.CanvasTexture(c);
  tex.colorSpace = THREE.SRGBColorSpace;
  return tex;
}

/** Torn-paper wallpaper stencil: "Now it's your turn" */
function drawWallStencilCanvas(c) {
  const w = c.width;
  const h = c.height;
  const ctx = c.getContext("2d");
  ctx.clearRect(0, 0, w, h);

  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  ctx.shadowColor = "rgba(8, 10, 8, 0.7)";
  ctx.shadowBlur = 18;
  ctx.fillStyle = "rgba(222, 224, 206, 0.68)";
  ctx.font = '700 132px "Instrument Serif", Georgia, serif';
  ctx.fillText("Now it's", w * 0.5, 130);
  ctx.fillText("your turn", w * 0.5, 274);

  // Subtle distressed grain holes so it feels stenciled into the damask wallpaper
  const rand = mulberry32(808);
  ctx.globalCompositeOperation = "destination-out";
  for (let i = 0; i < 650; i++) {
    ctx.fillStyle = `rgba(0,0,0,${(0.08 + rand() * 0.25).toFixed(2)})`;
    ctx.beginPath();
    ctx.arc(rand() * w, rand() * h, 1 + rand() * 4, 0, Math.PI * 2);
    ctx.fill();
  }
  ctx.globalCompositeOperation = "source-over";
}

function createWallStencilTexture() {
  const c = document.createElement("canvas");
  c.width = 1024;
  c.height = 420;
  drawWallStencilCanvas(c);
  const tex = new THREE.CanvasTexture(c);
  tex.colorSpace = THREE.SRGBColorSpace;
  return { canvas: c, texture: tex };
}

/** Live retro CRT green-phosphor terminal screen texture */
function createDeskTerminalCanvas() {
  const c = document.createElement("canvas");
  c.width = 1024;
  c.height = 700;
  const ctx = c.getContext("2d");
  return {
    canvas: c,
    ctx,
    texture: new THREE.CanvasTexture(c),
  };
}

function redrawDeskTerminal(term, elapsed) {
  const { ctx, canvas, texture } = term;
  const w = canvas.width;
  const h = canvas.height;

  // Deep phosphor CRT dark slate-teal glass
  const bg = ctx.createRadialGradient(w * 0.5, h * 0.45, 40, w * 0.5, h * 0.5, w * 0.65);
  bg.addColorStop(0, "#1c3338");
  bg.addColorStop(1, "#0b1518");
  ctx.fillStyle = bg;
  ctx.fillRect(0, 0, w, h);

  // Soft curved reflection glare
  ctx.save();
  ctx.globalAlpha = 0.08;
  ctx.fillStyle = "#cdeef0";
  ctx.beginPath();
  ctx.ellipse(w * 0.28, h * 0.18, w * 0.35, h * 0.16, -0.25, 0, Math.PI * 2);
  ctx.fill();
  ctx.restore();

  // Crisp glowing text
  ctx.textAlign = "left";
  ctx.fillStyle = "#f2efe6";
  ctx.font = '500 34px "Inter", system-ui, sans-serif';
  ctx.fillText("Give Tsugi a broken repo and an intent.", 68, 128);
  ctx.fillText("Local Rust handles the rest.", 68, 174);

  ctx.font = '500 30px "JetBrains Mono", monospace';
  ctx.fillStyle = "#8ce0b9";
  ctx.fillText('> tsugi fix "rebase failed"', 68, 286);
  ctx.fillStyle = "#ecd06f";
  ctx.fillText("  [probe]  6ms · REBASE_IN_PROGRESS", 68, 344);
  ctx.fillText("  [vault]  3-parent snapshot pinned", 68, 396);
  ctx.fillStyle = "#76f2b4";
  ctx.fillText("  ✓ resolved cleanly · zero loss", 68, 456);

  const cursorOn = Math.floor(elapsed * 2.2) % 2 === 0;
  ctx.fillStyle = "#eef6f2";
  ctx.fillText("> ", 68, 536);
  if (cursorOn) {
    ctx.fillRect(108, 508, 22, 34);
  }

  // Subtle horizontal CRT scanlines
  ctx.fillStyle = "rgba(0, 0, 0, 0.22)";
  for (let y = 0; y < h; y += 6) {
    ctx.fillRect(0, y, w, 2);
  }

  texture.colorSpace = THREE.SRGBColorSpace;
  texture.needsUpdate = true;
}

/* ==========================================================================
   WebGL World Initialization
   ========================================================================== */
const canvas = document.getElementById("world-canvas");
const fallbackEl = document.getElementById("webgl-fallback");

let renderer;
try {
  renderer = new THREE.WebGLRenderer({
    canvas,
    antialias: true,
    alpha: false,
    powerPreference: "high-performance",
  });
} catch {
  if (fallbackEl) fallbackEl.hidden = false;
  updateUI(0);
  throw new Error("WebGL unavailable");
}

renderer.outputColorSpace = THREE.SRGBColorSpace;
renderer.toneMapping = THREE.NoToneMapping;
renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
renderer.setSize(window.innerWidth, window.innerHeight, false);

const FOV = 42;
const FOV_RAD = THREE.MathUtils.degToRad(FOV);

function visibleSizeAt(dist, aspect) {
  const h = 2 * dist * Math.tan(FOV_RAD * 0.5);
  return { w: h * aspect, h };
}

/** Cover-fit geometry/UV helper for painted full-bleed textures */
function applyCoverUV(material, imgAspect, viewAspect) {
  const map = material.map;
  if (!map) return;
  if (viewAspect > imgAspect) {
    const scaleY = imgAspect / viewAspect;
    map.repeat.set(1, scaleY);
    map.offset.set(0, (1 - scaleY) * 0.5);
  } else {
    const scaleX = viewAspect / imgAspect;
    map.repeat.set(scaleX, 1);
    map.offset.set((1 - scaleX) * 0.5, 0);
  }
  map.needsUpdate = true;
}

/* Textures */
const texLoader = new THREE.TextureLoader();
const hillTex = texLoader.load("./assets/autumn-hill.jpg", (t) => {
  t.colorSpace = THREE.SRGBColorSpace;
  t.wrapS = t.wrapT = THREE.ClampToEdgeWrapping;
  t.anisotropy = Math.min(8, renderer.capabilities.getMaxAnisotropy());
  syncLayout();
});
const skyTex = texLoader.load("./assets/sky-clouds.jpg", (t) => {
  t.colorSpace = THREE.SRGBColorSpace;
  t.wrapS = t.wrapT = THREE.ClampToEdgeWrapping;
  t.anisotropy = Math.min(8, renderer.capabilities.getMaxAnisotropy());
  syncLayout();
});
const wallTex = texLoader.load("./assets/botanical-wall.jpg", (t) => {
  t.colorSpace = THREE.SRGBColorSpace;
  t.wrapS = t.wrapT = THREE.RepeatWrapping;
  t.repeat.set(2.2, 1.4);
  t.anisotropy = Math.min(8, renderer.capabilities.getMaxAnisotropy());
});
hillTex.colorSpace = THREE.SRGBColorSpace;
skyTex.colorSpace = THREE.SRGBColorSpace;
wallTex.colorSpace = THREE.SRGBColorSpace;

const heroLeafAsset = createHeroLeafTexture();
const heroLeafTex = heroLeafAsset.texture;
const blossomTex = createBlossomTexture();
const submergedAsset = createSubmergedTextTexture();
const submergedTextTex = submergedAsset.texture;
const shoreBankTex = createShoreBankTexture();
const parchmentAsset = createParchmentTexture();
const parchmentTex = parchmentAsset.texture;
const stencilAsset = createWallStencilTexture();
const stencilTex = stencilAsset.texture;
const deskTerm = createDeskTerminalCanvas();
redrawDeskTerminal(deskTerm, 0);

// Re-paint 3D canvas typography once web fonts (Instrument Serif / JetBrains Mono) finish loading!
if (document.fonts && document.fonts.ready) {
  document.fonts.ready.then(() => {
    drawHeroLeafCanvas(heroLeafAsset.canvas);
    heroLeafTex.needsUpdate = true;
    drawSubmergedTextCanvas(submergedAsset.canvas);
    submergedTextTex.needsUpdate = true;
    drawParchmentCanvas(parchmentAsset.canvas);
    parchmentTex.needsUpdate = true;
    drawWallStencilCanvas(stencilAsset.canvas);
    stencilTex.needsUpdate = true;
    redrawDeskTerminal(deskTerm, elapsed);
  });
}

const leafTextures = [
  createMapleLeafTexture("#ff5422", "#aa1a0f", 101),
  createMapleLeafTexture("#ff9824", "#c73a10", 202),
  createMapleLeafTexture("#ffcb3a", "#d66816", 303),
  createMapleLeafTexture("#e02b1c", "#7d0e0a", 404),
];

/* ==========================================================================
   Scene A — Chapters 01–04 Continuous Painted 3D World
   ========================================================================== */
const worldScene = new THREE.Scene();
worldScene.background = new THREE.Color("#0b8ef7");
const worldCamera = new THREE.PerspectiveCamera(FOV, window.innerWidth / window.innerHeight, 0.1, 100);
worldCamera.position.set(0, 0, 10);

const worldAmbient = new THREE.AmbientLight(0xfff5e6, 0.95);
worldScene.add(worldAmbient);
const worldSun = new THREE.DirectionalLight(0xffdfb0, 1.15);
worldSun.position.set(6, 7, 10);
worldScene.add(worldSun);

/* ---------- Chapter 01: Autumn Hill ---------- */
const hillGroup = new THREE.Group();
worldScene.add(hillGroup);

const hillMat = new THREE.MeshBasicMaterial({ map: hillTex, depthWrite: false });
const hillMesh = new THREE.Mesh(new THREE.PlaneGeometry(1, 1), hillMat);
hillMesh.position.z = -1.5;
hillGroup.add(hillMesh);

// Streaming painted 3D maple leaves across the opening hill sky
const hillLeaves = [];
const hillLeafGeo = new THREE.PlaneGeometry(0.55, 0.55, 4, 4);
{
  const pos = hillLeafGeo.attributes.position;
  for (let i = 0; i < pos.count; i++) {
    const x = pos.getX(i);
    const y = pos.getY(i);
    pos.setZ(i, Math.sin(x * 5) * 0.05 + y * y * 0.25);
  }
  hillLeafGeo.computeVertexNormals();
}
const hRand = mulberry32(7001);
for (let i = 0; i < 48; i++) {
  const mat = new THREE.MeshBasicMaterial({
    map: leafTextures[i % leafTextures.length],
    transparent: true,
    side: THREE.DoubleSide,
    depthWrite: false,
  });
  const m = new THREE.Mesh(hillLeafGeo, mat);
  const scale = 0.45 + hRand() * 1.15;
  m.scale.setScalar(scale);
  hillGroup.add(m);
  hillLeaves.push({
    mesh: m,
    baseX: lerp(-9, 9, hRand()),
    baseY: lerp(-3.5, 4.8, hRand()),
    baseZ: lerp(-0.8, 3.2, hRand()),
    speed: 0.4 + hRand() * 0.85,
    phase: hRand() * Math.PI * 2,
    spin: (hRand() - 0.5) * 2.2,
  });
}

/* ---------- Chapter 02: Sky & Hero Tumbling Leaf ---------- */
const skyGroup = new THREE.Group();
worldScene.add(skyGroup);

const skyMat = new THREE.MeshBasicMaterial({ map: skyTex, depthWrite: false });
const skyMesh = new THREE.Mesh(new THREE.PlaneGeometry(1, 1), skyMat);
skyMesh.position.z = -1.6;
skyGroup.add(skyMesh);

// Large curved 3D Hero Leaf carrying baked serif "From every angle"
const heroLeafGeo = new THREE.PlaneGeometry(4.4, 4.4, 24, 24);
{
  const pos = heroLeafGeo.attributes.position;
  for (let i = 0; i < pos.count; i++) {
    const x = pos.getX(i);
    const y = pos.getY(i);
    // Gentle organic cup curl so light glides naturally across the leaf
    const z = Math.sin(x * 0.65) * 0.16 + Math.cos(y * 0.72) * 0.12 - (x * x + y * y) * 0.025;
    pos.setZ(i, z);
  }
  heroLeafGeo.computeVertexNormals();
}
const heroLeafMat = new THREE.MeshBasicMaterial({
  map: heroLeafTex,
  transparent: true,
  side: THREE.DoubleSide,
  depthWrite: true,
});
const heroLeaf = new THREE.Mesh(heroLeafGeo, heroLeafMat);
heroLeaf.position.set(0, 0, 1.2);
skyGroup.add(heroLeaf);

// Swirling companion 3D maple leaves framing the sky ascent
const skyLeaves = [];
const sRand = mulberry32(7777);
for (let i = 0; i < 64; i++) {
  const mat = new THREE.MeshBasicMaterial({
    map: leafTextures[i % leafTextures.length],
    transparent: true,
    side: THREE.DoubleSide,
    depthWrite: false,
  });
  const m = new THREE.Mesh(hillLeafGeo, mat);
  m.scale.setScalar(0.35 + sRand() * 1.25);
  skyGroup.add(m);
  skyLeaves.push({
    mesh: m,
    baseX: lerp(-9.5, 9.5, sRand()),
    baseY: lerp(-5.0, 5.2, sRand()),
    // Keep foreground leaves clear behind heroLeaf center so typography reads cleanly
    baseZ: lerp(-0.85, 0.9, sRand()),
    speed: 0.35 + sRand() * 0.7,
    phase: sRand() * Math.PI * 2,
    spin: (sRand() - 0.5) * 2.4,
  });
}

/* ---------- Chapter 03: Emerald Koi Pond (Custom GLSL Voronoi Caustics) ---------- */
const pondGroup = new THREE.Group();
worldScene.add(pondGroup);

const pondUniforms = {
  uTime: { value: 0 },
  uResolution: { value: new THREE.Vector2(1440, 900) },
  uMouse: { value: new THREE.Vector2(0.5, 0.5) },
  uRippleOrigin: { value: new THREE.Vector2(0.5, 0.5) },
  uRippleTime: { value: 10.0 },
  uTextTex: { value: submergedTextTex },
};

const pondMat = new THREE.ShaderMaterial({
  uniforms: pondUniforms,
  depthWrite: false,
  vertexShader: /* glsl */ `
    varying vec2 vUv;
    void main() {
      vUv = uv;
      gl_Position = projectionMatrix * modelViewMatrix * vec4(position, 1.0);
    }
  `,
  fragmentShader: /* glsl */ `
    precision highp float;
    varying vec2 vUv;
    uniform float uTime;
    uniform vec2 uResolution;
    uniform vec2 uMouse;
    uniform vec2 uRippleOrigin;
    uniform float uRippleTime;
    uniform sampler2D uTextTex;

    vec2 hash22(vec2 p) {
      p = vec2(dot(p, vec2(127.1, 311.7)), dot(p, vec2(269.5, 183.3)));
      return fract(sin(p) * 43758.5453123);
    }

    // Crisp cellular Voronoi ridge distance for shimmering sunlit caustics
    float voronoiEdge(vec2 uv, float t) {
      vec2 i = floor(uv);
      vec2 f = fract(uv);
      float d1 = 8.0;
      float d2 = 8.0;
      for (int y = -1; y <= 1; y++) {
        for (int x = -1; x <= 1; x++) {
          vec2 n = vec2(float(x), float(y));
          vec2 rnd = hash22(i + n);
          vec2 p = 0.5 + 0.42 * sin(t + 6.2831 * rnd);
          vec2 r = n + p - f;
          float d = length(r);
          if (d < d1) { d2 = d1; d1 = d; }
          else if (d < d2) { d2 = d; }
        }
      }
      return d2 - d1;
    }

    void main() {
      float aspect = uResolution.x / max(1.0, uResolution.y);
      vec2 p = (vUv - 0.5) * vec2(aspect, 1.0);

      // Interactive concentric ripple bending water UVs
      vec2 rp = (vUv - uRippleOrigin) * vec2(aspect, 1.0);
      float rDist = length(rp);
      float rippleWave = sin(rDist * 38.0 - uRippleTime * 6.5) * exp(-rDist * 3.8) * exp(-uRippleTime * 1.15);
      vec2 rDir = normalize(rp + vec2(1e-4));
      vec2 wUv = vUv + rDir * rippleWave * 0.016;

      // Organic multi-wave liquid warp so caustics ripple like sunlit dappled water
      vec2 warp = vec2(
        sin(p.y * 6.4 + sin(p.x * 4.2 + uTime * 0.38) * 1.45 + uTime * 0.52),
        cos(p.x * 5.8 - sin(p.y * 4.8 - uTime * 0.34) * 1.35 - uTime * 0.44)
      ) * 0.088;

      // Dual-layer Voronoi caustics matching lettra.dev vibrant lime-emerald water lace
      float e1 = voronoiEdge((p + warp) * 4.6 + vec2(uTime * 0.08, -uTime * 0.05), uTime * 0.72);
      float e2 = voronoiEdge((p - warp * 0.65) * 7.8 + vec2(-uTime * 0.1, uTime * 0.07), uTime * 0.96 + 1.8);
      float web1 = pow(clamp(1.0 - e1 * 4.2, 0.0, 1.0), 2.8);
      float web2 = pow(clamp(1.0 - e2 * 4.8, 0.0, 1.0), 3.1) * 0.68;
      float caustic = clamp(web1 + web2, 0.0, 1.0);

      // Deep emerald pond gradient, warmer sunlit upper-right corner
      vec3 deepCol = vec3(0.02, 0.21, 0.17);
      vec3 midCol  = vec3(0.042, 0.35, 0.26);
      vec3 shallow = vec3(0.11, 0.54, 0.34);
      float sunSpot = smoothstep(1.35, 0.0, length(p - vec2(aspect * 0.36, 0.26)));
      float poolDepth = smoothstep(-0.6, 0.7, vUv.x * 0.65 + vUv.y * 0.35);
      vec3 water = mix(deepCol, midCol, poolDepth);
      water = mix(water, shallow, sunSpot * 0.55);

      // Subtle darker botanical riverbed patches beneath water
      float patchVal = sin(p.x * 3.1 + 0.5) * cos(p.y * 3.6 - 0.8) * 0.5 + 0.5;
      water *= mix(0.76, 1.08, patchVal);

      // Sample submerged "Make it safe." in aspect-locked coordinates (zero squashing on mobile!)
      vec2 pw = (wUv - 0.5) * vec2(aspect, 1.0);
      float txtW = aspect < 0.85 ? min(aspect * 0.78, 0.52) : 0.78;
      float txtH = txtW * 0.5;
      vec2 txtOrigin = aspect < 0.85 ? vec2(-txtW * 0.5, -txtH * 0.34) : vec2(-0.64, -0.22);
      vec2 tUv = (pw - txtOrigin) / vec2(txtW, txtH);
      tUv.x += sin(wUv.y * 22.0 + uTime * 1.3) * 0.008;
      tUv.y += cos(wUv.x * 16.0 - uTime * 1.1) * 0.006;
      if (tUv.x > 0.0 && tUv.x < 1.0 && tUv.y > 0.0 && tUv.y < 1.0) {
        vec4 txt = texture2D(uTextTex, tUv);
        vec3 submerged = mix(txt.rgb, water, 0.12);
        water = mix(water, submerged, txt.a * 0.94);
      }

      // Layer bright sunlit lime-chartreuse caustics OVER water and submerged text
      vec3 limeGlow = mix(vec3(0.46, 0.85, 0.28), vec3(0.84, 0.99, 0.46), sunSpot * 0.65 + 0.18);
      water += limeGlow * caustic * (0.46 + sunSpot * 0.42);

      // Ripple specular glint ring
      water += vec3(0.55, 0.95, 0.72) * max(0.0, rippleWave) * 0.42;

      gl_FragColor = vec4(water, 1.0);
    }
  `,
});

const pondMesh = new THREE.Mesh(new THREE.PlaneGeometry(1, 1), pondMat);
pondMesh.position.z = -1.2;
pondGroup.add(pondMesh);

// 5 articulated swimming Koi fish
function buildKoi(baseCol, spots, seed, scale) {
  const g = new THREE.Group();
  const bodyTex = createKoiTexture(baseCol, spots, seed);
  const bodyMat = new THREE.MeshBasicMaterial({ map: bodyTex });
  const finMat = new THREE.MeshBasicMaterial({
    color: baseCol,
    transparent: true,
    opacity: 0.72,
    side: THREE.DoubleSide,
  });

  // Soft shadow underneath koi
  const sh = new THREE.Mesh(
    new THREE.CircleGeometry(0.45, 20),
    new THREE.MeshBasicMaterial({ color: 0x021712, transparent: true, opacity: 0.38, depthWrite: false })
  );
  sh.scale.set(1.5, 0.42, 1);
  sh.position.set(0.06, -0.09, -0.08);
  g.add(sh);

  // Tapered teardrop body
  const bodyGeo = new THREE.SphereGeometry(0.32, 18, 12);
  bodyGeo.scale(1.9, 0.56, 0.32);
  const body = new THREE.Mesh(bodyGeo, bodyMat);
  g.add(body);

  // Soft tapered organic pectoral fins
  const pFinShape = new THREE.Shape();
  pFinShape.moveTo(0, 0);
  pFinShape.quadraticCurveTo(0.22, 0.16, 0.02, 0.28);
  pFinShape.quadraticCurveTo(-0.14, 0.14, -0.06, 0);
  pFinShape.closePath();
  const pFinGeo = new THREE.ShapeGeometry(pFinShape);
  const finL = new THREE.Mesh(pFinGeo, finMat);
  finL.position.set(0.14, 0.14, -0.02);
  finL.rotation.z = -0.35;
  g.add(finL);
  const finR = new THREE.Mesh(pFinGeo, finMat);
  finR.scale.y = -1;
  finR.position.set(0.14, -0.14, -0.02);
  finR.rotation.z = 0.35;
  g.add(finR);

  // Swaying tail pivot
  const tailPivot = new THREE.Group();
  tailPivot.position.set(-0.52, 0, 0);
  const tailShape = new THREE.Shape();
  tailShape.moveTo(0, 0);
  tailShape.lineTo(-0.46, 0.28);
  tailShape.quadraticCurveTo(-0.28, 0, -0.46, -0.28);
  tailShape.closePath();
  const tail = new THREE.Mesh(new THREE.ShapeGeometry(tailShape), finMat);
  tailPivot.add(tail);
  g.add(tailPivot);

  g.scale.setScalar(scale);
  return { group: g, tailPivot };
}

const koiSpecs = [
  { base: "#f5efe6", spots: ["#d94322", "#1e1b18"], seed: 11, scale: 1.0, rx: 3.8, ry: 2.3, spd: 0.24, ph: 0.4 },
  { base: "#de5a28", spots: ["#fff6ec", "#2b1710"], seed: 22, scale: 0.92, rx: 4.5, ry: 2.0, spd: 0.20, ph: 2.2 },
  { base: "#e6b84c", spots: ["#2b2218", "#f7edd7"], seed: 33, scale: 0.85, rx: 3.2, ry: 2.6, spd: -0.22, ph: 3.8 },
  { base: "#f7f3ed", spots: ["#c73222"], seed: 44, scale: 0.78, rx: 5.0, ry: 2.4, spd: 0.17, ph: 5.1 },
  { base: "#c89f68", spots: ["#4e3f2a", "#ebdcb9"], seed: 55, scale: 0.70, rx: 4.1, ry: 1.8, spd: -0.19, ph: 1.2 },
];
const kois = koiSpecs.map((sp) => {
  const k = buildKoi(sp.base, sp.spots, sp.seed, sp.scale);
  k.group.position.z = -0.35;
  pondGroup.add(k.group);
  return { ...k, ...sp };
});

// Floating white 5-petal plum blossoms on the pond surface
const blossoms = [];
const bRand = mulberry32(3141);
const blossomGeo = new THREE.PlaneGeometry(0.68, 0.68);
const blossomMat = new THREE.MeshBasicMaterial({
  map: blossomTex,
  transparent: true,
  depthWrite: false,
});
for (let i = 0; i < 8; i++) {
  const b = new THREE.Mesh(blossomGeo, blossomMat);
  const bx = lerp(-5.8, 5.8, bRand());
  const by = lerp(-3.0, 3.0, bRand());
  b.position.set(bx, by, 0.1);
  b.scale.setScalar(0.75 + bRand() * 0.45);
  pondGroup.add(b);
  blossoms.push({ mesh: b, bx, by, ph: bRand() * Math.PI * 2, spin: (bRand() - 0.5) * 0.28 });
}

// Fallen red/amber maple leaves resting on the pond lower edge
const pondLeaves = [];
const pLeafData = [
  { x: 1.3, y: -1.8, s: 2.1, r: 0.4, ti: 0 },
  { x: 2.9, y: -2.0, s: 2.35, r: -0.6, ti: 1 },
  { x: 5.1, y: -2.1, s: 2.2, r: 0.9, ti: 2 },
  { x: 5.5, y: 2.2, s: 1.4, r: -1.1, ti: 3 },
  { x: -4.8, y: 2.1, s: 1.25, r: 0.6, ti: 1 },
];
pLeafData.forEach((d, i) => {
  const lm = new THREE.Mesh(
    new THREE.PlaneGeometry(d.s, d.s),
    new THREE.MeshBasicMaterial({
      map: leafTextures[d.ti],
      transparent: true,
      depthWrite: false,
    })
  );
  lm.position.set(d.x, d.y, 0.22);
  lm.rotation.z = d.r;
  pondGroup.add(lm);
  pondLeaves.push({ mesh: lm, bx: d.x, by: d.y, br: d.r, ph: i * 1.4 });
});

/* ---------- Chapter 04: Autumn Shore Bank & Parchment ---------- */
const shoreGroup = new THREE.Group();
worldScene.add(shoreGroup);

const shoreMat = new THREE.MeshBasicMaterial({ map: shoreBankTex, depthWrite: false });
const shoreMesh = new THREE.Mesh(new THREE.PlaneGeometry(1, 1), shoreMat);
shoreMesh.position.z = -1.1;
shoreGroup.add(shoreMesh);

// Angled weathered parchment sheet ("Notes from the repo") with gentle curl
const parchmentGeo = new THREE.PlaneGeometry(4.65, 5.82, 22, 22);
{
  const pos = parchmentGeo.attributes.position;
  for (let i = 0; i < pos.count; i++) {
    const x = pos.getX(i);
    const y = pos.getY(i);
    pos.setZ(i, Math.sin(x * 0.45) * 0.06 + Math.cos(y * 0.4) * 0.04);
  }
  parchmentGeo.computeVertexNormals();
}
const parchmentShadow = new THREE.Mesh(
  new THREE.PlaneGeometry(4.78, 5.95),
  new THREE.MeshBasicMaterial({ color: 0x261005, transparent: true, opacity: 0.32, depthWrite: false })
);
parchmentShadow.position.set(0.14, -0.18, -0.18);
parchmentShadow.rotation.z = 0.22;
shoreGroup.add(parchmentShadow);

const parchmentMesh = new THREE.Mesh(
  parchmentGeo,
  new THREE.MeshBasicMaterial({ map: parchmentTex, transparent: true, depthWrite: true })
);
parchmentMesh.position.set(0.05, 0.0, -0.05);
parchmentMesh.rotation.z = 0.22;
shoreGroup.add(parchmentMesh);

// Faceted painted 3D river rocks framing the parchment (clear of title ink!)
const rockSpecs = [
  { x: -2.18, y: 2.58, sx: 0.85, sy: 0.56, sz: 0.48, rot: 0.5, seed: 501 },
  { x: 2.52, y: 1.52, sx: 1.12, sy: 0.78, sz: 0.65, rot: -0.4, seed: 502 },
  { x: 3.55, y: -1.55, sx: 1.18, sy: 0.74, sz: 0.68, rot: 0.8, seed: 503 },
  { x: -3.28, y: 1.55, sx: 0.62, sy: 0.44, sz: 0.36, rot: 1.1, seed: 504 },
  { x: 2.95, y: -3.15, sx: 1.05, sy: 0.68, sz: 0.55, rot: 0.2, seed: 505 },
];
rockSpecs.forEach((rk) => {
  const geo = new THREE.IcosahedronGeometry(0.75, 1);
  const mat = new THREE.MeshStandardMaterial({
    map: createRockTexture(rk.seed),
    roughness: 0.9,
    metalness: 0.02,
    flatShading: true,
  });
  const m = new THREE.Mesh(geo, mat);
  m.position.set(rk.x, rk.y, 0.25);
  m.scale.set(rk.sx, rk.sy, rk.sz);
  m.rotation.set(0.25, rk.rot, rk.rot * 0.4);
  shoreGroup.add(m);

  // Soft contact shadow oval
  const sh = new THREE.Mesh(
    new THREE.CircleGeometry(0.75, 18),
    new THREE.MeshBasicMaterial({ color: 0x241206, transparent: true, opacity: 0.28, depthWrite: false })
  );
  sh.position.set(rk.x + 0.14, rk.y - 0.18, -0.02);
  sh.scale.set(rk.sx * 1.05, rk.sy * 1.05, 1);
  shoreGroup.add(sh);
});

// Floating accent blossoms on left shallows + maple leaves framing parchment cleanly
const shoreAccents = [
  { x: -4.9, y: -2.2, s: 0.68, map: blossomTex, r: 0.2 },
  { x: -3.6, y: -0.4, s: 0.58, map: blossomTex, r: 0.9 },
  { x: 1.55, y: -2.75, s: 1.45, map: leafTextures[0], r: 0.55 },
  { x: -2.78, y: 2.02, s: 1.08, map: leafTextures[2], r: -0.8 },
  { x: -4.1, y: -1.1, s: 1.05, map: leafTextures[1], r: 0.4 },
];
shoreAccents.forEach((a) => {
  const m = new THREE.Mesh(
    new THREE.PlaneGeometry(a.s, a.s),
    new THREE.MeshBasicMaterial({ map: a.map, transparent: true, depthWrite: false })
  );
  m.position.set(a.x, a.y, 0.12);
  m.rotation.z = a.r;
  shoreGroup.add(m);
});

/* ==========================================================================
   Offscreen Render Target for Shore -> Center CRT Screen Seamless Pull-Back
   ========================================================================== */
const rtW = 1280;
const rtH = 860;
const shoreRT = new THREE.WebGLRenderTarget(rtW, rtH, {
  minFilter: THREE.LinearFilter,
  magFilter: THREE.LinearFilter,
});

/* ==========================================================================
   Scene B — Chapter 05: Lamp-Lit Retro CRT Desk Pull-Back Finale
   ========================================================================== */
const deskScene = new THREE.Scene();
deskScene.background = new THREE.Color("#070907");
const deskCamera = new THREE.PerspectiveCamera(FOV, window.innerWidth / window.innerHeight, 0.1, 100);

// Warm cozy lamp lighting
deskScene.add(new THREE.AmbientLight(0x463d2d, 0.85));
const keyLamp = new THREE.PointLight(0xffcb82, 42, 18, 1.5);
keyLamp.position.set(-4.2, 1.8, 3.6);
deskScene.add(keyLamp);
const rightLamp = new THREE.PointLight(0xffe1aa, 38, 16, 1.5);
rightLamp.position.set(4.5, 1.6, 3.2);
deskScene.add(rightLamp);
const frontFill = new THREE.DirectionalLight(0xd8e8dc, 0.55);
frontFill.position.set(0, 2, 8);
deskScene.add(frontFill);

// Botanical damask back wall
const wallMat = new THREE.MeshStandardMaterial({
  map: wallTex,
  roughness: 0.92,
  metalness: 0.02,
});
const wallMesh = new THREE.Mesh(new THREE.PlaneGeometry(34, 18), wallMat);
wallMesh.position.set(0, 2.0, -3.2);
deskScene.add(wallMesh);

// Torn-paper stencil wall text: "Now it's your turn" — positioned cleanly between nav & CRT stack
const stencilMesh = new THREE.Mesh(
  new THREE.PlaneGeometry(6.6, 2.55),
  new THREE.MeshBasicMaterial({ map: stencilTex, transparent: true, depthWrite: false })
);
stencilMesh.position.set(0.0, 3.28, -3.02);
deskScene.add(stencilMesh);

// Warm dark wooden desk tabletop slab
const deskSlab = new THREE.Mesh(
  new THREE.BoxGeometry(34, 0.5, 8),
  new THREE.MeshStandardMaterial({ color: 0x16120e, roughness: 0.86, metalness: 0.08 })
);
deskSlab.position.set(0, -2.02, 0.5);
deskScene.add(deskSlab);

// Builder helper for chunky vintage CRT monitors
function buildCRT(opts) {
  const { w, h, d, bodyCol, screenMat, tiltY = 0, tiltZ = 0 } = opts;
  const g = new THREE.Group();

  // Outer wooden/plastic cabinet
  const cab = new THREE.Mesh(
    new THREE.BoxGeometry(w, h, d),
    new THREE.MeshStandardMaterial({ color: bodyCol, roughness: 0.68, metalness: 0.08 })
  );
  cab.position.z = -d * 0.5;
  g.add(cab);

  // Dark inner recessed bezel frame
  const bezel = new THREE.Mesh(
    new THREE.PlaneGeometry(w * 0.88, h * 0.84),
    new THREE.MeshStandardMaterial({ color: 0x0e1010, roughness: 0.72 })
  );
  bezel.position.z = 0.012;
  g.add(bezel);

  // Glowing screen glass
  const scr = new THREE.Mesh(new THREE.PlaneGeometry(w * 0.82, h * 0.76), screenMat);
  scr.position.z = 0.025;
  g.add(scr);

  g.rotation.y = tiltY;
  g.rotation.z = tiltZ;
  return { group: g, screen: scr };
}

// CENTER HERO CRT SCREEN SHADER: live shoreRT + CRT scanlines + smooth crossfade into live Tsugi Terminal!
const crtUniforms = {
  uShoreTex: { value: shoreRT.texture },
  uTermTex: { value: deskTerm.texture },
  uScanAmt: { value: 0.0 },
  uTermFade: { value: 0.0 },
};

const centerScreenMat = new THREE.ShaderMaterial({
  uniforms: crtUniforms,
  vertexShader: /* glsl */ `
    varying vec2 vUv;
    void main() {
      vUv = uv;
      gl_Position = projectionMatrix * modelViewMatrix * vec4(position, 1.0);
    }
  `,
  fragmentShader: /* glsl */ `
    precision highp float;
    varying vec2 vUv;
    uniform sampler2D uShoreTex;
    uniform sampler2D uTermTex;
    uniform float uScanAmt;
    uniform float uTermFade;

    void main() {
      // Gentle curved CRT barrel distortion when pulling back
      vec2 centered = vUv * 2.0 - 1.0;
      float bend = uScanAmt * 0.04;
      vec2 uv = vUv + centered * dot(centered, centered) * bend;

      vec3 shore = texture2D(uShoreTex, clamp(uv, 0.0, 1.0)).rgb;
      vec3 term  = texture2D(uTermTex, clamp(uv, 0.0, 1.0)).rgb;
      vec3 col = mix(shore, term, uTermFade);

      // Horizontal CRT scanlines & faint luminous aperture vignette
      float scan = 0.5 + 0.5 * sin(uv.y * 540.0);
      col *= mix(1.0, 0.87 + 0.13 * scan, uScanAmt);

      float vig = smoothstep(1.48, 0.42, length(centered));
      col *= mix(1.0, mix(0.78, 1.08, vig), uScanAmt);

      // Subtle cool glass rim glare upper-left
      float glare = smoothstep(0.55, 0.0, length(centered - vec2(-0.42, 0.48))) * 0.07 * uScanAmt;
      col += vec3(0.75, 0.9, 0.85) * glare;

      gl_FragColor = vec4(col, 1.0);
    }
  `,
});

const CENTER_W = 4.35;
const CENTER_H = 3.55;
const CENTER_SCR_W = CENTER_W * 0.82;
const CENTER_SCR_H = CENTER_H * 0.76;

const centerCRT = buildCRT({
  w: CENTER_W,
  h: CENTER_H,
  d: 1.5,
  bodyCol: 0x5c361d, // warm vintage walnut wood cabinet
  screenMat: centerScreenMat,
});
centerCRT.group.position.set(0, -0.02, 0.15);
deskScene.add(centerCRT.group);

// Flanking Retro CRT Monitors replaying earlier chapters
const skyCRT = buildCRT({
  w: 2.55,
  h: 2.15,
  d: 1.15,
  bodyCol: 0x453526,
  screenMat: new THREE.MeshBasicMaterial({ map: skyTex }),
  tiltY: 0.22,
  tiltZ: 0.04,
});
skyCRT.group.position.set(-3.45, -0.78, -0.55);
deskScene.add(skyCRT.group);

const topLeftCRT = buildCRT({
  w: 2.1,
  h: 1.65,
  d: 1.05,
  bodyCol: 0xb7a78d, // retro beige plastic
  screenMat: new THREE.MeshBasicMaterial({ map: shoreBankTex }),
  tiltY: 0.16,
  tiltZ: -0.06,
});
topLeftCRT.group.position.set(-2.05, 1.55, -1.45);
deskScene.add(topLeftCRT.group);

const topRightCRT = buildCRT({
  w: 2.15,
  h: 1.65,
  d: 1.05,
  bodyCol: 0xb83822, // terracotta red CRT
  screenMat: new THREE.MeshBasicMaterial({ map: hillTex }),
  tiltY: -0.18,
  tiltZ: 0.03,
});
topRightCRT.group.position.set(2.35, 1.48, -1.35);
deskScene.add(topRightCRT.group);

// Right wide charcoal monitor replaying animated caustic pond shader
const rightPondCRT = buildCRT({
  w: 3.15,
  h: 2.25,
  d: 1.18,
  bodyCol: 0x26211c,
  screenMat: new THREE.MeshBasicMaterial({ color: 0x0f5d47 }),
  tiltY: -0.22,
});
rightPondCRT.group.position.set(3.75, -0.68, -0.45);
deskScene.add(rightPondCRT.group);

// Assign live pond shader clone onto right CRT (without giant text)
const miniPondMat = new THREE.ShaderMaterial({
  uniforms: { uTime: pondUniforms.uTime },
  vertexShader: /* glsl */ `
    varying vec2 vUv;
    void main() { vUv = uv; gl_Position = projectionMatrix * modelViewMatrix * vec4(position, 1.0); }
  `,
  fragmentShader: /* glsl */ `
    precision highp float;
    varying vec2 vUv;
    uniform float uTime;
    void main() {
      vec2 p = vUv * 8.0;
      float w = sin(p.x + uTime * 1.1) * cos(p.y - uTime * 0.9);
      float c = pow(clamp(0.5 + 0.5 * sin(p.x * 1.7 + w * 2.2 + uTime) * cos(p.y * 1.6 - w * 1.8), 0.0, 1.0), 4.0);
      vec3 col = mix(vec3(0.03, 0.24, 0.19), vec3(0.10, 0.45, 0.30), vUv.y);
      col += vec3(0.54, 0.94, 0.42) * c * 0.85;
      gl_FragColor = vec4(col, 1.0);
    }
  `,
});
rightPondCRT.screen.material = miniPondMat;

// Stacked vintage books beneath top-right red CRT
const bookColors = [0xd8c8a8, 0x3b4d4f, 0x6b2c20];
bookColors.forEach((col, i) => {
  const bk = new THREE.Mesh(
    new THREE.BoxGeometry(2.35 - i * 0.12, 0.34, 1.4),
    new THREE.MeshStandardMaterial({ color: col, roughness: 0.88 })
  );
  bk.position.set(2.35, -0.05 + i * 0.34, -1.25);
  deskScene.add(bk);
});

// Vintage mechanical keyboard directly in front of center CRT
const kbGroup = new THREE.Group();
kbGroup.position.set(1.55, -1.62, 1.58);
kbGroup.rotation.x = 0.16;
kbGroup.rotation.y = -0.06;
const kbBase = new THREE.Mesh(
  new THREE.BoxGeometry(3.25, 0.24, 1.12),
  new THREE.MeshStandardMaterial({ color: 0xa79a82, roughness: 0.8 })
);
kbGroup.add(kbBase);
const keyMatLight = new THREE.MeshStandardMaterial({ color: 0xe6dcc8, roughness: 0.7 });
const keyMatDark = new THREE.MeshStandardMaterial({ color: 0x6d6658, roughness: 0.75 });
const keyMatAccent = new THREE.MeshStandardMaterial({ color: 0xd94e2a, roughness: 0.65 });
const keyGeo = new THREE.BoxGeometry(0.16, 0.08, 0.16);
for (let r = 0; r < 4; r++) {
  for (let c = 0; c < 13; c++) {
    const isEsc = r === 0 && c === 0;
    const isEdge = c === 0 || c === 12;
    const km = isEsc ? keyMatAccent : isEdge ? keyMatDark : keyMatLight;
    const key = new THREE.Mesh(keyGeo, km);
    key.position.set(-1.32 + c * 0.22, 0.14, -0.34 + r * 0.22);
    kbGroup.add(key);
  }
}
deskScene.add(kbGroup);

// Vintage red desk lamp (left) & brass lamp (right)
function buildLamp(colorHex, x, side) {
  const g = new THREE.Group();
  const mat = new THREE.MeshStandardMaterial({ color: colorHex, roughness: 0.42, metalness: 0.35 });
  const base = new THREE.Mesh(new THREE.CylinderGeometry(0.45, 0.55, 0.22, 16), mat);
  base.position.y = 0.11;
  g.add(base);
  const arm = new THREE.Mesh(new THREE.CylinderGeometry(0.055, 0.055, 2.5, 10), mat);
  arm.position.set(side * -0.18, 1.32, 0);
  arm.rotation.z = side * 0.22;
  g.add(arm);
  const shade = new THREE.Mesh(
    new THREE.ConeGeometry(0.55, 0.65, 18, 1, true),
    new THREE.MeshStandardMaterial({ color: colorHex, roughness: 0.4, side: THREE.DoubleSide })
  );
  shade.position.set(side * 0.25, 2.38, 0.12);
  shade.rotation.z = side * -0.68;
  g.add(shade);
  const bulb = new THREE.Mesh(
    new THREE.SphereGeometry(0.14, 12, 12),
    new THREE.MeshBasicMaterial({ color: 0xfff3cb })
  );
  bulb.position.set(side * 0.34, 2.24, 0.12);
  g.add(bulb);
  g.position.set(x, -1.78, 1.15);
  return g;
}
deskScene.add(buildLamp(0xa92e1b, -5.35, 1));
deskScene.add(buildLamp(0xb8a369, 5.55, -1));

// Ceramic mug left & wooden pencil cup right
const mug = new THREE.Mesh(
  new THREE.CylinderGeometry(0.28, 0.25, 0.62, 18),
  new THREE.MeshStandardMaterial({ color: 0x8f5b3c, roughness: 0.78 })
);
mug.position.set(-4.15, -1.46, 1.35);
deskScene.add(mug);

const cup = new THREE.Mesh(
  new THREE.CylinderGeometry(0.26, 0.22, 0.56, 14),
  new THREE.MeshStandardMaterial({ color: 0xb08050, roughness: 0.85 })
);
cup.position.set(4.55, -1.49, 1.25);
deskScene.add(cup);
const pencilColors = [0xd94e2a, 0xecd06f, 0x2c6e58, 0x5c361d];
pencilColors.forEach((col, i) => {
  const pen = new THREE.Mesh(
    new THREE.CylinderGeometry(0.032, 0.032, 0.92, 6),
    new THREE.MeshStandardMaterial({ color: col, roughness: 0.7 })
  );
  pen.position.set(4.46 + i * 0.06, -1.16, 1.25 + (i % 2) * 0.06);
  pen.rotation.z = -0.18 + i * 0.12;
  deskScene.add(pen);
});

/* ==========================================================================
   Layout / Resize Synchronization
   ========================================================================== */
function syncLayout() {
  const w = window.innerWidth;
  const h = window.innerHeight;
  const aspect = w / Math.max(1, h);

  renderer.setSize(w, h, false);
  worldCamera.aspect = aspect;
  worldCamera.updateProjectionMatrix();
  deskCamera.aspect = aspect;
  deskCamera.updateProjectionMatrix();

  pondUniforms.uResolution.value.set(w, h);

  // Full-bleed planes covering viewport at z = -1.5/-1.6/-1.2/-1.1
  const hillSz = visibleSizeAt(11.5, aspect);
  hillMesh.scale.set(hillSz.w * 1.08, hillSz.h * 1.08, 1);
  applyCoverUV(hillMat, 16 / 9, aspect);

  const skySz = visibleSizeAt(11.6, aspect);
  skyMesh.scale.set(skySz.w * 1.08, skySz.h * 1.08, 1);
  applyCoverUV(skyMat, 16 / 9, aspect);

  const pondSz = visibleSizeAt(11.2, aspect);
  pondMesh.scale.set(pondSz.w * 1.06, pondSz.h * 1.06, 1);

  const shoreSz = visibleSizeAt(11.1, aspect);
  shoreMesh.scale.set(shoreSz.w * 1.12, shoreSz.h * 1.12, 1);
  applyCoverUV(shoreMat, 16 / 9, aspect);

  // Scale hero leaf & parchment slightly smaller on narrow mobile portrait viewports
  const narrowScale = aspect < 0.85 ? 0.68 : aspect < 1.15 ? 0.85 : 1.0;
  heroLeaf.scale.setScalar(narrowScale);
  parchmentMesh.scale.setScalar(narrowScale * 0.94);
  parchmentShadow.scale.setScalar(narrowScale * 0.94);

  measureCliAnchor();
}
window.addEventListener("resize", syncLayout);
syncLayout();

/* ==========================================================================
   Input Tracking (Scroll, Pointer Parallax, Interactive Pond Ripples)
   ========================================================================== */
let targetT = 0;
let smoothT = 0;
let pointerX = 0;
let pointerY = 0;
let smoothPX = 0;
let smoothPY = 0;

function readScroll() {
  targetT = clamp(window.scrollY / maxScrollY(), 0, 1);
  if (reducedMotion) smoothT = targetT;
}
window.addEventListener("scroll", readScroll, { passive: true });
readScroll();

window.addEventListener(
  "pointermove",
  (e) => {
    const nx = (e.clientX / Math.max(1, window.innerWidth)) * 2 - 1;
    const ny = (e.clientY / Math.max(1, window.innerHeight)) * 2 - 1;
    pointerX = nx;
    pointerY = ny;
    pondUniforms.uMouse.value.set(
      e.clientX / Math.max(1, window.innerWidth),
      1 - e.clientY / Math.max(1, window.innerHeight)
    );
  },
  { passive: true }
);

window.addEventListener("pointerdown", (e) => {
  if (activeModal) return;
  if (smoothT > 0.34 && smoothT < 0.62) {
    pondUniforms.uRippleOrigin.value.set(
      e.clientX / Math.max(1, window.innerWidth),
      1 - e.clientY / Math.max(1, window.innerHeight)
    );
    pondUniforms.uRippleTime.value = 0.0;
  }
});

/* ==========================================================================
   Main Animation Loop (Paused When Tab Hidden)
   ========================================================================== */
let lastTime = performance.now();
let elapsed = 0;
let lastTermDraw = -1;
let rafId = 0;
let paused = document.hidden;

function renderFrame(now) {
  if (paused) return;
  rafId = requestAnimationFrame(renderFrame);

  const dt = Math.min(0.05, Math.max(0.001, (now - lastTime) * 0.001));
  lastTime = now;
  elapsed += dt;

  // Exponential damping for silky scroll inertia
  if (reducedMotion) {
    smoothT = targetT;
    smoothPX = 0;
    smoothPY = 0;
  } else {
    const k = 1 - Math.exp(-8.5 * dt);
    smoothT += (targetT - smoothT) * k;
    smoothPX += (pointerX - smoothPX) * (1 - Math.exp(-5 * dt));
    smoothPY += (pointerY - smoothPY) * (1 - Math.exp(-5 * dt));
  }

  const t = smoothT;
  const aspect = window.innerWidth / Math.max(1, window.innerHeight);

  // Sync frosted spatial UI
  updateUI(t);

  // Animate pond shader time & ripple ring decay
  pondUniforms.uTime.value = elapsed;
  pondUniforms.uRippleTime.value += dt;

  // Periodic crisp blinking terminal cursor inside the desk CRT
  if (t > 0.80 && Math.floor(elapsed * 2.2) !== lastTermDraw) {
    lastTermDraw = Math.floor(elapsed * 2.2);
    redrawDeskTerminal(deskTerm, elapsed);
  }

  /* ----------------------------------------------------------------------
     Chapter Positioning & Seamless Camera Choreography (worldScene)
     ---------------------------------------------------------------------- */
  const vw = visibleSizeAt(10, aspect).w;
  const vh = visibleSizeAt(10, aspect).h;

  // 01 Hill -> slides down out of view as camera climbs into sky (t: 0.12 -> 0.24)
  const hillOut = easeInOutCubic(smoothstep(0.11, 0.23, t));
  hillGroup.visible = t < 0.26;
  if (hillGroup.visible) {
    hillGroup.position.set(-smoothPX * 0.18, -hillOut * vh * 1.16 + smoothPY * 0.12, 0);
    for (let i = 0; i < hillLeaves.length; i++) {
      const l = hillLeaves[i];
      const u = ((l.baseX + elapsed * l.speed * 1.35 + 10) % 20) - 10;
      l.mesh.position.set(
        u,
        l.baseY + Math.sin(elapsed * 1.4 + l.phase) * 0.55 + (u + 10) * 0.12,
        l.baseZ
      );
      l.mesh.rotation.set(
        Math.sin(elapsed * 1.6 + l.phase) * 0.7,
        elapsed * l.spin * 0.7,
        Math.cos(elapsed * 1.1 + l.phase) * 0.9
      );
    }
  }

  // 02 Sky -> slides down into place (0.11->0.23), then glides up (0.31->0.43)
  const skyIn = easeInOutCubic(smoothstep(0.11, 0.23, t));
  const skyOut = easeInOutCubic(smoothstep(0.32, 0.43, t));
  skyGroup.visible = t > 0.09 && t < 0.45;
  if (skyGroup.visible) {
    skyGroup.position.set(
      -smoothPX * 0.22,
      (1 - skyIn) * vh * 1.16 + skyOut * vh * 1.15 + smoothPY * 0.14,
      0
    );
    // Hero leaf swoops gracefully into dead center, tilting gently with scroll & pointer
    const leafSettle = smoothstep(0.15, 0.26, t);
    heroLeaf.position.set(
      lerp(-1.2, 0, leafSettle) + Math.sin(elapsed * 0.65) * 0.12,
      lerp(1.4, -0.05, leafSettle) + Math.cos(elapsed * 0.55) * 0.1,
      lerp(0.2, 1.35, leafSettle)
    );
    heroLeaf.rotation.set(
      lerp(0.42, 0.05, leafSettle) + smoothPY * 0.16 + Math.sin(elapsed * 0.7) * 0.04,
      lerp(-0.48, 0.08, leafSettle) + smoothPX * 0.24 + Math.cos(elapsed * 0.5) * 0.05,
      lerp(-0.36, -0.06, leafSettle) + smoothstep(0.26, 0.36, t) * 0.25
    );
    for (let i = 0; i < skyLeaves.length; i++) {
      const l = skyLeaves[i];
      const u = ((l.baseY - elapsed * l.speed * 0.6 + 6) % 12) - 6;
      l.mesh.position.set(
        l.baseX + Math.sin(elapsed * 0.9 + l.phase) * 0.7,
        u,
        l.baseZ
      );
      l.mesh.rotation.set(
        elapsed * l.spin * 0.55,
        Math.sin(elapsed + l.phase) * 0.9,
        elapsed * l.spin * 0.45
      );
    }
  }

  // 03 Koi Pond -> dives in from bottom (0.32->0.43), then pans left toward shore (0.56->0.66)
  const pondIn = easeInOutCubic(smoothstep(0.32, 0.43, t));
  const pondOut = easeInOutCubic(smoothstep(0.56, 0.66, t));
  pondGroup.visible = t > 0.30 && t < 0.68;
  if (pondGroup.visible) {
    pondGroup.position.set(
      -pondOut * vw * 1.08 - smoothPX * 0.14,
      -(1 - pondIn) * vh * 1.15 + smoothPY * 0.1,
      0
    );
    for (let i = 0; i < kois.length; i++) {
      const k = kois[i];
      const a = elapsed * k.spd + k.ph;
      const nx = Math.cos(a) * k.rx;
      const ny = Math.sin(a * 1.15) * k.ry;
      const dx = -Math.sin(a) * k.rx * k.spd;
      const dy = Math.cos(a * 1.15) * k.ry * 1.15 * k.spd;
      k.group.position.x = nx;
      k.group.position.y = ny;
      k.group.rotation.z = Math.atan2(dy, dx);
      k.tailPivot.rotation.z = Math.sin(elapsed * 6.2 + k.ph) * 0.36;
    }
    for (let i = 0; i < blossoms.length; i++) {
      const b = blossoms[i];
      b.mesh.position.x = b.bx + Math.sin(elapsed * 0.45 + b.ph) * 0.16;
      b.mesh.position.y = b.by + Math.cos(elapsed * 0.38 + b.ph) * 0.12;
      b.mesh.rotation.z = b.ph + elapsed * b.spin;
    }
    for (let i = 0; i < pondLeaves.length; i++) {
      const pl = pondLeaves[i];
      pl.mesh.position.x = pl.bx + Math.sin(elapsed * 0.32 + pl.ph) * 0.14;
      pl.mesh.position.y = pl.by + Math.cos(elapsed * 0.28 + pl.ph) * 0.08;
      pl.mesh.rotation.z = pl.br + Math.sin(elapsed * 0.4 + pl.ph) * 0.06;
    }
  }

  // 04 Autumn Shore -> glides in from right (0.56->0.66), stays active as source for CRT screen!
  const shoreIn = easeInOutCubic(smoothstep(0.56, 0.66, t));
  shoreGroup.visible = t > 0.54;
  if (shoreGroup.visible) {
    shoreGroup.position.set(
      (1 - shoreIn) * vw * 1.08 - (t < 0.74 ? smoothPX * 0.1 : 0),
      t < 0.74 ? smoothPY * 0.08 : 0,
      0
    );
  }

  /* ----------------------------------------------------------------------
     Rendering Path: Direct worldScene OR Seamless CRT Pull-Back (deskScene)
     ---------------------------------------------------------------------- */
  if (t < 0.74) {
    renderer.setRenderTarget(null);
    renderer.render(worldScene, worldCamera);
  } else {
    // 1. Render live shore scene directly into offscreen render target mapped to center CRT
    const savedVis = [hillGroup.visible, skyGroup.visible, pondGroup.visible];
    hillGroup.visible = false;
    skyGroup.visible = false;
    pondGroup.visible = false;
    shoreGroup.visible = true;
    shoreGroup.position.set(0, 0, 0);

    const prevAspect = worldCamera.aspect;
    worldCamera.aspect = CENTER_SCR_W / CENTER_SCR_H;
    worldCamera.updateProjectionMatrix();
    renderer.setRenderTarget(shoreRT);
    renderer.render(worldScene, worldCamera);
    renderer.setRenderTarget(null);

    worldCamera.aspect = prevAspect;
    worldCamera.updateProjectionMatrix();
    [hillGroup.visible, skyGroup.visible, pondGroup.visible] = savedVis;

    // 2. Compute exact camera pull-back distance: starts full-screen inside center CRT glass!
    const zMatch = 0.175 + CENTER_SCR_H / (2 * Math.tan(FOV_RAD * 0.5));
    const zFinal = aspect < 0.85 ? 16.5 : aspect < 1.15 ? 13.8 : 12.2;
    const pull = easeInOutCubic(smoothstep(0.79, 0.96, t));

    crtUniforms.uScanAmt.value = smoothstep(0.74, 0.82, t);
    crtUniforms.uTermFade.value = smoothstep(0.84, 0.91, t);

    deskCamera.position.set(
      smoothPX * 0.42 * pull,
      lerp(-0.02, 0.25, pull) - smoothPY * 0.2 * pull,
      lerp(zMatch, zFinal, pull)
    );
    deskCamera.lookAt(0, lerp(-0.02, -0.45, pull), 0);

    // Subtle organic warm lamp breath
    keyLamp.intensity = 40 + Math.sin(elapsed * 1.9) * 2.5;
    rightLamp.intensity = 36 + Math.cos(elapsed * 1.5) * 2.0;

    renderer.render(deskScene, deskCamera);
  }
}

document.addEventListener("visibilitychange", () => {
  paused = document.hidden;
  if (!paused) {
    lastTime = performance.now();
    rafId = requestAnimationFrame(renderFrame);
  } else {
    cancelAnimationFrame(rafId);
  }
});

lastTime = performance.now();
rafId = requestAnimationFrame(renderFrame);
