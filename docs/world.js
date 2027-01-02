/**
 * TSUGI (次) v0.4.0 — One-Story Continuous Painterly 3D Scroll World
 * Zero-build Three.js / WebGL ES module inspired by lettra.dev.
 *
 * One continuous physical space driven by a quintic C2-damped scroll t ∈ [0, 1]:
 *   0.00 – 0.14  Autumn Hill (blue-sky-keyed maple tree inside shared sky dome;
 *                "Git, unbound." shatters left-to-right into wind-blown dust particles!)
 *   0.14 – 0.30  Sky Ascent (camera rises past tree canopy into cumulus clouds;
 *                deeply serrated kintsugi hero leaf flies out on a Catmull-Rom spline)
 *   0.30 – 0.46  Horizon Pitch-Down (camera tilts 0° -> -90° over misty caustic ocean)
 *   0.46 – 0.58  Emerald Koi Pond (Voronoi caustics, koi, ripples, submerged serif)
 *   0.58 – 0.73  Lateral Drone Pan (same y=0 plane: water laps feathered mossy shore & parchment)
 *   0.73 – 1.00  Zero-Pop Color-Matched CRT Zoom-Out -> Scanlines -> Retro Lamp-Lit Desk Finale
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
   Quintic C2 Math & Deterministic PRNG
   ========================================================================== */
const clamp = (v, lo, hi) => Math.max(lo, Math.min(hi, v));
const lerp = (a, b, t) => a + (b - a) * t;
const sstep = (e0, e1, x) => {
  const t = clamp((x - e0) / (e1 - e0), 0, 1);
  return t * t * t * (t * (t * 6 - 15) + 10);
};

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
   UI Wiring (Runs even if WebGL is unavailable)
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
document.querySelectorAll("[data-open-modal]").forEach((b) =>
  b.addEventListener("click", () => openModal(b.dataset.openModal))
);
document.querySelectorAll("[data-close-modal]").forEach((el) =>
  el.addEventListener("click", closeModal)
);
window.addEventListener("keydown", (e) => {
  if (e.key === "Escape") closeModal();
});

let activeScenario = "rebase";
const tCmdEl = document.getElementById("t-cmd");
const tOutEl = document.getElementById("t-out");
function renderTermLines(lines) {
  if (!tOutEl) return;
  tOutEl.textContent = "";
  for (const [cls, text] of lines) {
    const s = document.createElement("span");
    s.className = cls;
    s.textContent = text;
    tOutEl.appendChild(s);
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
document.querySelectorAll(".t-tab").forEach((b) =>
  b.addEventListener("click", () => selectScenario(b.dataset.tsc))
);
document.getElementById("t-undo-btn")?.addEventListener("click", () => {
  if (tCmdEl) tCmdEl.textContent = "tsugi undo";
  renderTermLines(TERMINAL_SCENARIOS[activeScenario].undo);
});
selectScenario("rebase");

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
document.getElementById("scroll-pill")?.addEventListener("click", () => jumpToT(0.24));
document.querySelectorAll(".cdot[data-jump-t]").forEach((dot) => {
  dot.addEventListener("click", () => jumpToT(parseFloat(dot.dataset.jumpT)));
});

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
  heroAnchorDy = 24 - targetBottom;
}
measureCliAnchor();

function setPillVisible(el, alpha) {
  if (!el) return;
  if (alpha > 0.01) {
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
  glassNav?.classList.toggle("is-dark", t > 0.045);

  const idx = t < 0.14 ? 0 : t < 0.30 ? 1 : t < 0.58 ? 2 : t < 0.74 ? 3 : 4;
  chapterDots.forEach((d, i) => d.classList.toggle("is-active", i === idx));

  // Synchronized left-to-right dissolve mask matching the blowing 3D dust particles!
  if (heroContent && heroOverlay) {
    if (reducedMotion) {
      const a = 1 - sstep(0.01, 0.09, t);
      heroOverlay.style.opacity = a.toFixed(3);
      heroOverlay.style.visibility = a <= 0.01 ? "hidden" : "visible";
      heroContent.style.webkitMaskImage = "none";
      heroContent.style.maskImage = "none";
    } else if (t <= 0.008) {
      heroOverlay.style.opacity = "1";
      heroOverlay.style.visibility = "visible";
      heroContent.style.webkitMaskImage = "none";
      heroContent.style.maskImage = "none";
    } else if (t >= 0.115) {
      heroOverlay.style.opacity = "0";
      heroOverlay.style.visibility = "hidden";
    } else {
      const wipe = sstep(0.008, 0.105, t);
      const cutPct = lerp(-18, 128, wipe);
      const mask = `linear-gradient(90deg, transparent ${(cutPct - 18).toFixed(1)}%, rgba(0,0,0,0.45) ${(cutPct - 4).toFixed(1)}%, #000 ${(cutPct + 12).toFixed(1)}%)`;
      heroOverlay.style.visibility = "visible";
      heroOverlay.style.opacity = "1";
      heroContent.style.webkitMaskImage = mask;
      heroContent.style.maskImage = mask;
    }
  }

  if (cliPillWrap) {
    const move = sstep(0.0, 0.13, t);
    const dx = lerp(heroAnchorDx, 0, move);
    const dy = lerp(heroAnchorDy, 0, move);
    cliPillWrap.style.transform = `translate3d(calc(-50% + ${dx.toFixed(1)}px), ${dy.toFixed(1)}px, 0)`;
  }

  if (scrollPill) {
    const sAlpha = 1 - sstep(0.0, 0.055, t);
    scrollPill.style.opacity = sAlpha.toFixed(3);
    scrollPill.style.pointerEvents = sAlpha > 0.2 ? "auto" : "none";
  }

  setPillVisible(rmSky, sstep(0.18, 0.22, t) * (1 - sstep(0.28, 0.32, t)));
  setPillVisible(rmPond, sstep(0.47, 0.50, t) * (1 - sstep(0.56, 0.60, t)));
  setPillVisible(rmShore, sstep(0.65, 0.68, t) * (1 - sstep(0.715, 0.74, t)));
  setPillVisible(rmDesk, sstep(0.92, 0.96, t));

  finaleBrand?.classList.toggle("is-visible", t > 0.94);
}

/* ==========================================================================
   Procedural Painterly CanvasTexture Generators
   ========================================================================== */
function drawMaplePath(ctx, cx, cy, r) {
  const lobes = [
    [-0.14, 0.92],
    [-0.58, 0.72],  [-0.42, 0.44],
    [-0.96, 0.28],  [-0.78, 0.08], [-0.92, -0.08], [-0.50, -0.04],
    [-0.64, -0.58], [-0.36, -0.44], [-0.28, -0.66], [-0.14, -0.34],
    [0.0, -1.0],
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
      ctx.quadraticCurveTo(
        cx + (plx + lx) * 0.5 * r * 0.92,
        cy + (ply + ly) * 0.5 * r * 0.88 - r * 0.08,
        px,
        py
      );
    }
  }
  ctx.closePath();
}

/** Deeply serrated painterly autumn hero leaf matching lettra.dev screenshot 3 */
function drawHeroLeafCanvas(c) {
  const size = c.width;
  const ctx = c.getContext("2d");
  ctx.clearRect(0, 0, size, size);

  // Curved delicate twig stem top-left
  ctx.strokeStyle = "#6c2c12";
  ctx.lineWidth = 10;
  ctx.lineCap = "round";
  ctx.beginPath();
  ctx.moveTo(size * 0.08, size * 0.14);
  ctx.quadraticCurveTo(size * 0.14, size * 0.20, size * 0.22, size * 0.28);
  ctx.stroke();

  // Graceful 42-tooth fine serrated contour tapering to a delicate curved apex
  const rand = mulberry32(4201);
  ctx.save();
  ctx.beginPath();
  ctx.moveTo(size * 0.20, size * 0.25);
  const teeth = 36;
  for (let i = 1; i <= teeth; i++) {
    const u = i / teeth;
    const uPrev = (i - 0.5) / teeth;
    const env = Math.pow(Math.sin(u * Math.PI), 0.78);
    const envP = Math.pow(Math.sin(uPrev * Math.PI), 0.78);
    const baseR = env * 0.265;
    const tipR = envP * 0.265 + (i < teeth - 1 ? 0.022 * envP : 0);
    const mx = lerp(0.20, 0.85, u);
    const my = lerp(0.25, 0.84, u);
    const px = lerp(0.20, 0.85, uPrev);
    const py = lerp(0.25, 0.84, uPrev);
    ctx.quadraticCurveTo(
      (px + tipR * 0.68) * size, (py - tipR * 0.68) * size,
      (mx + baseR * 0.68) * size, (my - baseR * 0.68) * size
    );
  }
  for (let i = teeth - 1; i >= 0; i--) {
    const u = i / teeth;
    const uPrev = (i + 0.5) / teeth;
    const env = Math.pow(Math.sin(u * Math.PI), 0.78);
    const envP = Math.pow(Math.sin(uPrev * Math.PI), 0.78);
    const baseR = env * 0.258;
    const tipR = envP * 0.258 + (i > 1 ? 0.024 * envP : 0);
    const mx = lerp(0.20, 0.85, u);
    const my = lerp(0.25, 0.84, u);
    const px = lerp(0.20, 0.85, uPrev);
    const py = lerp(0.25, 0.84, uPrev);
    ctx.quadraticCurveTo(
      (px - tipR * 0.68) * size, (py + tipR * 0.68) * size,
      (mx - baseR * 0.68) * size, (my + baseR * 0.68) * size
    );
  }
  ctx.closePath();

  const grad = ctx.createLinearGradient(size * 0.18, size * 0.24, size * 0.82, size * 0.82);
  grad.addColorStop(0.0, "#ffbe2e");
  grad.addColorStop(0.24, "#ff8118");
  grad.addColorStop(0.55, "#ee3f12");
  grad.addColorStop(0.84, "#cb2110");
  grad.addColorStop(1.0, "#8f130c");
  ctx.fillStyle = grad;
  ctx.fill();
  ctx.clip();

  // Warm sunlit golden rim & painterly blotches
  for (let i = 0; i < 82; i++) {
    const x = (0.14 + rand() * 0.74) * size;
    const y = (0.16 + rand() * 0.72) * size;
    const rad = 22 + rand() * 84;
    const g = ctx.createRadialGradient(x, y, 0, x, y, rad);
    if (rand() > 0.44) {
      g.addColorStop(0, "rgba(255, 206, 62, 0.28)");
      g.addColorStop(1, "rgba(255, 206, 62, 0)");
    } else {
      g.addColorStop(0, "rgba(138, 16, 10, 0.28)");
      g.addColorStop(1, "rgba(138, 16, 10, 0)");
    }
    ctx.fillStyle = g;
    ctx.beginPath();
    ctx.arc(x, y, rad, 0, Math.PI * 2);
    ctx.fill();
  }

  for (let i = 0; i < 160; i++) {
    ctx.fillStyle = `rgba(92, 12, 8, ${(0.08 + rand() * 0.22).toFixed(2)})`;
    ctx.beginPath();
    ctx.arc((0.18 + rand() * 0.68) * size, (0.2 + rand() * 0.65) * size, 1.5 + rand() * 4, 0, Math.PI * 2);
    ctx.fill();
  }

  // Kintsugi golden midrib & delicate branching veins
  ctx.strokeStyle = "rgba(255, 224, 118, 0.72)";
  ctx.lineWidth = 4.5;
  ctx.lineCap = "round";
  ctx.beginPath();
  ctx.moveTo(size * 0.21, size * 0.26);
  ctx.quadraticCurveTo(size * 0.54, size * 0.53, size * 0.85, size * 0.84);
  ctx.stroke();

  ctx.strokeStyle = "rgba(255, 212, 112, 0.34)";
  ctx.lineWidth = 2.4;
  for (let u = 0.22; u < 0.86; u += 0.1) {
    const px = lerp(0.21, 0.85, u) * size;
    const py = lerp(0.26, 0.84, u) * size;
    const len = Math.sin(u * Math.PI) * 195;
    ctx.beginPath();
    ctx.moveTo(px, py);
    ctx.lineTo(px + len * 0.7, py - len * 0.45);
    ctx.moveTo(px, py);
    ctx.lineTo(px - len * 0.45, py + len * 0.7);
    ctx.stroke();
  }
  ctx.restore();

  // Crisp editorial typography tilted naturally across the leaf
  ctx.save();
  ctx.translate(size * 0.50, size * 0.51);
  ctx.rotate(-0.22);
  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  ctx.shadowColor = "rgba(92, 12, 8, 0.46)";
  ctx.shadowBlur = 16;
  ctx.shadowOffsetY = 4;
  ctx.fillStyle = "#fffcf5";
  ctx.font = '600 94px "Instrument Serif", Georgia, serif';
  ctx.fillText("From every", 0, -40);
  ctx.fillText("angle", 0, 52);
  ctx.shadowBlur = 8;
  ctx.font = '500 22px "JetBrains Mono", monospace';
  ctx.fillStyle = "rgba(255, 240, 198, 0.94)";
  ctx.fillText("libgit2 <10ms · Tier-0 <2ms", 0, 126);
  ctx.restore();
}

function createHeroLeafAsset() {
  const c = document.createElement("canvas");
  c.width = 1024;
  c.height = 1024;
  drawHeroLeafCanvas(c);
  const texture = new THREE.CanvasTexture(c);
  texture.colorSpace = THREE.SRGBColorSpace;
  texture.anisotropy = 8;
  return { canvas: c, texture };
}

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
  ctx.strokeStyle = "rgba(255,220,130,0.5)";
  ctx.lineWidth = 2.5;
  ctx.beginPath();
  ctx.moveTo(128, 224);
  ctx.lineTo(128, 36);
  ctx.moveTo(128, 152);
  ctx.lineTo(54, 100);
  ctx.moveTo(128, 152);
  ctx.lineTo(202, 100);
  ctx.stroke();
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

function createSubmergedAsset() {
  const c = document.createElement("canvas");
  c.width = 1024;
  c.height = 512;
  drawSubmergedTextCanvas(c);
  const texture = new THREE.CanvasTexture(c);
  texture.colorSpace = THREE.SRGBColorSpace;
  return { canvas: c, texture };
}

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
      ctx.ellipse(35 + rand() * 175, 24 + rand() * 80, 18 + rand() * 34, 14 + rand() * 24, rand() * Math.PI, 0, Math.PI * 2);
      ctx.fill();
    }
  }
  const tex = new THREE.CanvasTexture(c);
  tex.colorSpace = THREE.SRGBColorSpace;
  return tex;
}

/** Transparent-left-edge shore bank overlay so live caustic water laps onto the bank! */
function createShoreOverlayTexture() {
  const w = 1920;
  const h = 1080;
  const c = document.createElement("canvas");
  c.width = w;
  c.height = h;
  const ctx = c.getContext("2d");
  const rand = mulberry32(9901);
  ctx.clearRect(0, 0, w, h);

  function traceBank(offsetX) {
    ctx.beginPath();
    ctx.moveTo(w, 0);
    for (let y = 0; y <= h; y += 18) {
      const wave =
        Math.sin(y * 0.0052) * 86 +
        Math.sin(y * 0.013 + 1.2) * 38 +
        Math.cos(y * 0.0029) * 58;
      ctx.lineTo(w * 0.25 + offsetX + wave, y);
    }
    ctx.lineTo(w, h);
    ctx.closePath();
  }

  traceBank(-48);
  ctx.fillStyle = "rgba(176, 214, 152, 0.24)";
  ctx.fill();

  traceBank(-12);
  ctx.fillStyle = "rgba(186, 178, 128, 0.65)";
  ctx.fill();

  traceBank(22);
  const soilGrad = ctx.createLinearGradient(w * 0.2, 0, w, h);
  soilGrad.addColorStop(0.0, "#7f8f4b");
  soilGrad.addColorStop(0.28, "#a26224");
  soilGrad.addColorStop(0.68, "#7e3a13");
  soilGrad.addColorStop(1.0, "#5c250b");
  ctx.fillStyle = soilGrad;
  ctx.fill();

  ctx.save();
  ctx.clip();

  for (let i = 0; i < 420; i++) {
    ctx.fillStyle =
      rand() > 0.5
        ? `rgba(184, 102, 34, ${(0.06 + rand() * 0.14).toFixed(2)})`
        : `rgba(82, 36, 12, ${(0.08 + rand() * 0.16).toFixed(2)})`;
    ctx.beginPath();
    ctx.ellipse(w * 0.16 + rand() * w * 0.88, rand() * h, 30 + rand() * 120, 20 + rand() * 70, rand() * Math.PI, 0, Math.PI * 2);
    ctx.fill();
  }

  const leafColors = [
    ["#e83a1d", "#9c190f"],
    ["#f2701f", "#b83010"],
    ["#f7b32b", "#cf6e14"],
    ["#c62319", "#78110c"],
    ["#ff8a24", "#c44714"],
  ];
  for (let i = 0; i < 360; i++) {
    const rightBias = 0.26 + Math.pow(rand(), 0.72) * 0.78;
    const lx = rightBias * w;
    const ly = rand() * h;
    const size = 28 + rand() * 54;
    const [p, s] = leafColors[Math.floor(rand() * leafColors.length)];
    ctx.save();
    ctx.translate(lx, ly);
    ctx.rotate(rand() * Math.PI * 2);
    ctx.globalAlpha = 0.68 + rand() * 0.3;
    ctx.fillStyle = "rgba(38, 16, 6, 0.26)";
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

  for (let i = 0; i < 64; i++) {
    const gx = w * (0.28 + rand() * 0.70);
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
  ctx.restore();

  const tex = new THREE.CanvasTexture(c);
  tex.colorSpace = THREE.SRGBColorSpace;
  tex.anisotropy = 8;
  return tex;
}

function drawParchmentCanvas(c) {
  const w = c.width;
  const h = c.height;
  const ctx = c.getContext("2d");
  const rand = mulberry32(1337);
  ctx.clearRect(0, 0, w, h);

  ctx.beginPath();
  const margin = 44;
  const step = 28;
  for (let x = margin; x <= w - margin; x += step) {
    const y = margin + (rand() - 0.5) * 14;
    if (x === margin) ctx.moveTo(x, y);
    else ctx.lineTo(x, y);
  }
  for (let y = margin; y <= h - margin; y += step) ctx.lineTo(w - margin + (rand() - 0.5) * 18, y);
  for (let x = w - margin; x >= margin; x -= step) ctx.lineTo(x, h - margin + (rand() - 0.5) * 16);
  for (let y = h - margin; y >= margin; y -= step) ctx.lineTo(margin + (rand() - 0.5) * 16, y);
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

  const left = 112;
  ctx.fillStyle = "#261b12";
  ctx.textAlign = "left";
  ctx.font = '400 76px "Instrument Serif", Georgia, serif';
  ctx.fillText("Notes from the repo", left, 186);

  ctx.font = 'italic 30px "Instrument Serif", Georgia, serif';
  ctx.fillStyle = "#57402c";
  ctx.fillText("Tsugi v0.4.0  ·  Apache-2.0  ·  Local-first Rust", left, 240);

  ctx.strokeStyle = "rgba(62, 42, 24, 0.28)";
  ctx.lineWidth = 2;
  ctx.beginPath();
  ctx.moveTo(left, 272);
  ctx.lineTo(w - 120, 272);
  ctx.stroke();

  const bodyFont = '400 33px Georgia, "Times New Roman", serif';
  ctx.font = bodyFont;
  ctx.fillStyle = "#2c1f14";
  const drawLines = (arr, startY, lh) => {
    arr.forEach((line, i) => ctx.fillText(line, left, startY + i * lh));
    return startY + arr.length * lh;
  };
  let y = 342;
  y = drawLines(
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
  ctx.font = '500 28px "JetBrains Mono", monospace';
  ctx.fillStyle = "#2c1f14";
  ctx.fillText("Overall Pass .......... 100.0%", left, y); y += 44;
  ctx.fillText("Data Loss Gate ........   0.0%", left, y); y += 44;
  ctx.fillText("Curated OOD Suite .....  93.3% (28/30)", left, y); y += 64;
  ctx.font = bodyFont;
  ctx.fillStyle = "#2c1f14";
  y = drawLines(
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

  const ev = ctx.createRadialGradient(w * 0.5, h * 0.5, w * 0.25, w * 0.5, h * 0.5, w * 0.72);
  ev.addColorStop(0, "rgba(120, 82, 42, 0)");
  ev.addColorStop(1, "rgba(120, 82, 42, 0.22)");
  ctx.fillStyle = ev;
  ctx.fillRect(0, 0, w, h);
  ctx.restore();
  ctx.strokeStyle = "rgba(130, 92, 48, 0.24)";
  ctx.lineWidth = 3;
  ctx.stroke();
}

function createParchmentAsset() {
  const c = document.createElement("canvas");
  c.width = 1024;
  c.height = 1280;
  drawParchmentCanvas(c);
  const texture = new THREE.CanvasTexture(c);
  texture.colorSpace = THREE.SRGBColorSpace;
  texture.anisotropy = 8;
  return { canvas: c, texture };
}

function createRockTexture(seed) {
  const c = document.createElement("canvas");
  c.width = 256;
  c.height = 256;
  const ctx = c.getContext("2d");
  const rand = mulberry32(seed);
  ctx.fillStyle = "#a3a49d";
  ctx.fillRect(0, 0, 256, 256);
  for (let i = 0; i < 65; i++) {
    ctx.fillStyle =
      rand() > 0.7
        ? "rgba(116, 128, 92, 0.34)"
        : rand() > 0.4
          ? "rgba(218, 220, 212, 0.28)"
          : "rgba(96, 98, 94, 0.32)";
    ctx.beginPath();
    ctx.arc(rand() * 256, rand() * 256, 10 + rand() * 44, 0, Math.PI * 2);
    ctx.fill();
  }
  const tex = new THREE.CanvasTexture(c);
  tex.colorSpace = THREE.SRGBColorSpace;
  return tex;
}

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

function createWallStencilAsset() {
  const c = document.createElement("canvas");
  c.width = 1024;
  c.height = 420;
  drawWallStencilCanvas(c);
  const texture = new THREE.CanvasTexture(c);
  texture.colorSpace = THREE.SRGBColorSpace;
  return { canvas: c, texture };
}

function createDeskTerminalCanvas() {
  const c = document.createElement("canvas");
  c.width = 1024;
  c.height = 640;
  return { canvas: c, ctx: c.getContext("2d"), texture: new THREE.CanvasTexture(c) };
}

function redrawDeskTerminal(term, elapsed) {
  const { ctx, canvas, texture } = term;
  const w = canvas.width;
  const h = canvas.height;
  const bg = ctx.createRadialGradient(w * 0.5, h * 0.45, 40, w * 0.5, h * 0.5, w * 0.65);
  bg.addColorStop(0, "#1c3338");
  bg.addColorStop(1, "#0b1518");
  ctx.fillStyle = bg;
  ctx.fillRect(0, 0, w, h);

  ctx.textAlign = "left";
  ctx.fillStyle = "#f2efe6";
  ctx.font = '500 34px "Inter", system-ui, sans-serif';
  ctx.fillText("Give Tsugi a broken repo and an intent.", 68, 120);
  ctx.fillText("Local Rust handles the rest.", 68, 166);

  ctx.font = '500 30px "JetBrains Mono", monospace';
  ctx.fillStyle = "#8ce0b9";
  ctx.fillText('> tsugi fix "rebase failed"', 68, 274);
  ctx.fillStyle = "#ecd06f";
  ctx.fillText("  [probe]  6ms · REBASE_IN_PROGRESS", 68, 330);
  ctx.fillText("  [vault]  3-parent snapshot pinned", 68, 382);
  ctx.fillStyle = "#76f2b4";
  ctx.fillText("  ✓ resolved cleanly · zero loss", 68, 440);

  const cursorOn = Math.floor(elapsed * 2.2) % 2 === 0;
  ctx.fillStyle = "#eef6f2";
  ctx.fillText("> ", 68, 514);
  if (cursorOn) ctx.fillRect(108, 486, 22, 34);

  ctx.fillStyle = "rgba(0, 0, 0, 0.2)";
  for (let y = 0; y < h; y += 6) ctx.fillRect(0, y, w, 2);

  texture.colorSpace = THREE.SRGBColorSpace;
  texture.needsUpdate = true;
}

/* ==========================================================================
   WebGL Renderer Setup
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

function applyCoverUV(map, imgAspect, viewAspect) {
  if (!map) return;
  if (viewAspect > imgAspect) {
    const sy = imgAspect / viewAspect;
    map.repeat.set(1, sy);
    map.offset.set(0, (1 - sy) * 0.5);
  } else {
    const sx = viewAspect / imgAspect;
    map.repeat.set(sx, 1);
    map.offset.set((1 - sx) * 0.5, 0);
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

const heroLeafAsset = createHeroLeafAsset();
const heroLeafTex = heroLeafAsset.texture;
const blossomTex = createBlossomTexture();
const submergedAsset = createSubmergedAsset();
const submergedTextTex = submergedAsset.texture;
const shoreOverlayTex = createShoreOverlayTexture();
const parchmentAsset = createParchmentAsset();
const parchmentTex = parchmentAsset.texture;
const stencilAsset = createWallStencilAsset();
const stencilTex = stencilAsset.texture;
const deskTerm = createDeskTerminalCanvas();
redrawDeskTerminal(deskTerm, 0);

const leafTextures = [
  createMapleLeafTexture("#ff5422", "#aa1a0f", 101),
  createMapleLeafTexture("#ff9824", "#c73a10", 202),
  createMapleLeafTexture("#ffcb3a", "#d66816", 303),
  createMapleLeafTexture("#e02b1c", "#7d0e0a", 404),
];

/* ==========================================================================
   Scene A — Unified Continuous 3D World Space
   ========================================================================== */
const worldScene = new THREE.Scene();
worldScene.background = new THREE.Color("#2996f3");
const worldCamera = new THREE.PerspectiveCamera(FOV, window.innerWidth / window.innerHeight, 0.1, 140);

worldScene.add(new THREE.AmbientLight(0xfff5e6, 1.0));
const worldSun = new THREE.DirectionalLight(0xffdfb0, 1.05);
worldSun.position.set(12, 18, 12);
worldScene.add(worldSun);

/* ---------- ONE Shared Sky Backdrop spanning Chapters 01 -> 03 ---------- */
const skyBackdrop = new THREE.Mesh(
  new THREE.PlaneGeometry(1, 1),
  new THREE.MeshBasicMaterial({ map: skyTex, depthWrite: false, fog: false })
);
worldScene.add(skyBackdrop);

/* ---------- Autumn Hill & Maple Tree keyed directly into Shared Sky Dome ----------
   Removes ONLY pure cerulean sky blue from autumn-hill.jpg so the crimson tree,
   mossy stones, amber grass, and warm horizon clouds sit INSIDE sky-clouds.jpg!
   Zero horizontal cut line anywhere! */
const hillUniforms = {
  uMap: { value: hillTex },
  uOpacity: { value: 1.0 },
  uUvScale: { value: new THREE.Vector2(1, 1) },
  uUvOffset: { value: new THREE.Vector2(0, 0) },
};

const hillMat = new THREE.ShaderMaterial({
  uniforms: hillUniforms,
  transparent: true,
  depthWrite: false,
  vertexShader: /* glsl */ `
    varying vec2 vUv;
    void main() { vUv = uv; gl_Position = projectionMatrix * modelViewMatrix * vec4(position, 1.0); }
  `,
  fragmentShader: /* glsl */ `
    precision highp float;
    varying vec2 vUv;
    uniform sampler2D uMap;
    uniform float uOpacity;
    uniform vec2 uUvScale;
    uniform vec2 uUvOffset;
    void main() {
      vec2 uv = vUv * uUvScale + uUvOffset;
      vec3 col = texture2D(uMap, clamp(uv, 0.0, 1.0)).rgb;

      // Key out cerulean sky blue while preserving red maple leaves, amber grass, grey stones & warm clouds
      float warmMax = max(col.r, col.g * 0.90);
      float blueExcess = col.b - warmMax;
      float isSky = smoothstep(0.05, 0.24, blueExcess);

      // Preserve soft warm ivory horizon clouds along lower sky ridge
      float luma = dot(col, vec3(0.299, 0.587, 0.114));
      float isWarmCloud = smoothstep(0.72, 0.90, luma) * smoothstep(0.18, 0.0, blueExcess);

      // Gentle edge alpha & despilling on outer maple canopy tips
      float alpha = max(1.0 - isSky, isWarmCloud);
      col.b = mix(col.b, min(col.b, warmMax + 0.04), smoothstep(0.0, 0.12, blueExcess) * alpha);

      // Grounded bottom anchor stays opaque until camera tilts past the canopy
      float softFade = uOpacity;
      gl_FragColor = vec4(col, alpha * softFade);
    }
  `,
});
const hillLayer = new THREE.Mesh(new THREE.PlaneGeometry(1, 1), hillMat);
worldScene.add(hillLayer);

/* ---------- Hero Title Wind-Blown Particle Dissolve (THREE.Points!) ----------
   Samples "Git, unbound." + subtitle aligned to the exact DOM hero rect,
   shattering left-to-right into crisp white & warm-gold dust sweeping into the tree! */
const MAX_HERO_PARTICLES = 4600;
const heroDustGeo = new THREE.BufferGeometry();
const heroDustPos = new Float32Array(MAX_HERO_PARTICLES * 3);
const heroDustDelay = new Float32Array(MAX_HERO_PARTICLES);
const heroDustSeed = new Float32Array(MAX_HERO_PARTICLES * 3);
const heroDustSize = new Float32Array(MAX_HERO_PARTICLES);
heroDustGeo.setAttribute("position", new THREE.BufferAttribute(heroDustPos, 3));
heroDustGeo.setAttribute("aDelay", new THREE.BufferAttribute(heroDustDelay, 1));
heroDustGeo.setAttribute("aSeed", new THREE.BufferAttribute(heroDustSeed, 3));
heroDustGeo.setAttribute("aSize", new THREE.BufferAttribute(heroDustSize, 1));

const heroDustUniforms = {
  uProgress: { value: 0.0 },
  uTime: { value: 0.0 },
  uPixelRatio: { value: Math.min(window.devicePixelRatio || 1, 2) },
  uOpacity: { value: 1.0 },
};

const heroDustMat = new THREE.ShaderMaterial({
  uniforms: heroDustUniforms,
  transparent: true,
  depthWrite: false,
  vertexShader: /* glsl */ `
    attribute float aDelay;
    attribute vec3 aSeed;
    attribute float aSize;
    uniform float uProgress;
    uniform float uTime;
    uniform float uPixelRatio;
    varying float vAlpha;
    varying float vGold;

    void main() {
      // Sweep starts on LEFT edge of text (near the tree) and travels right!
      float localP = clamp((uProgress - aDelay) / 0.44, 0.0, 1.0);
      float eased = localP * localP * (3.0 - 2.0 * localP);

      vec3 p = position;
      // Blow leftward directly into the red maple tree canopy with organic curl drift
      p.x -= eased * (3.2 + aSeed.x * 4.4);
      p.y += sin(localP * 6.283 + aSeed.y * 12.0 + uTime * 1.4) * eased * 0.65 + (aSeed.y - 0.35) * eased * 2.2;
      p.z += (aSeed.z - 0.5) * eased * 3.8;

      vec4 mv = modelViewMatrix * vec4(p, 1.0);
      gl_Position = projectionMatrix * mv;

      // Crisp dust sparkle size rising as text bursts, shrinking as particles vanish
      float life = smoothstep(0.0, 0.07, localP) * (1.0 - smoothstep(0.45, 1.0, localP));
      gl_PointSize = aSize * uPixelRatio * (1.0 + sin(localP * 3.1415) * 0.65) * (9.5 / max(2.0, -mv.z));
      vAlpha = life;
      vGold = step(0.84, aSeed.z);
    }
  `,
  fragmentShader: /* glsl */ `
    precision highp float;
    uniform float uOpacity;
    varying float vAlpha;
    varying float vGold;
    void main() {
      vec2 d = gl_PointCoord - 0.5;
      float r = length(d);
      if (r > 0.5) discard;
      float soft = smoothstep(0.5, 0.08, r);
      vec3 col = mix(vec3(1.0, 0.99, 0.96), vec3(0.98, 0.84, 0.44), vGold);
      gl_FragColor = vec4(col, soft * vAlpha * uOpacity);
    }
  `,
});

const heroDustPoints = new THREE.Points(heroDustGeo, heroDustMat);
heroDustPoints.frustumCulled = false;
worldScene.add(heroDustPoints);

function rebuildHeroDustParticles() {
  if (!heroContent) return;
  const rect = heroContent.getBoundingClientRect();
  if (rect.width < 10 || rect.height < 10) return;

  const cw = 640;
  const ch = Math.max(240, Math.round(cw * (rect.height / rect.width)));
  const c = document.createElement("canvas");
  c.width = cw;
  c.height = ch;
  const ctx = c.getContext("2d");
  ctx.clearRect(0, 0, cw, ch);

  const scale = cw / rect.width;
  const h1 = heroContent.querySelector(".hero-serif");
  const sub = heroContent.querySelector(".hero-sub");
  ctx.fillStyle = "#ffffff";
  ctx.textAlign = "center";
  ctx.textBaseline = "middle";

  if (h1) {
    const r = h1.getBoundingClientRect();
    const cs = getComputedStyle(h1);
    const fs = parseFloat(cs.fontSize) * scale;
    const lh = parseFloat(cs.lineHeight) * scale;
    const cx = (r.left - rect.left + r.width * 0.5) * scale;
    const cy = (r.top - rect.top) * scale;
    ctx.font = `${cs.fontWeight} ${fs.toFixed(1)}px ${cs.fontFamily}`;
    ctx.fillText("Git,", cx, cy + lh * 0.46);
    ctx.fillText("unbound.", cx, cy + lh * 1.44);
  }
  if (sub) {
    const r = sub.getBoundingClientRect();
    const cs = getComputedStyle(sub);
    const fs = parseFloat(cs.fontSize) * scale;
    const lh = parseFloat(cs.lineHeight) * scale;
    const cx = (r.left - rect.left + r.width * 0.5) * scale;
    const cy = (r.top - rect.top) * scale;
    ctx.font = `${cs.fontWeight} ${fs.toFixed(1)}px ${cs.fontFamily}`;
    const lines = [
      "Give Tsugi a broken repo and an intent.",
      "Local-first Rust fixes, guards, and undoes",
      "every change right on your machine.",
    ];
    lines.forEach((line, i) => ctx.fillText(line, cx, cy + (i + 0.5) * lh));
  }

  const img = ctx.getImageData(0, 0, cw, ch).data;
  const hits = [];
  for (let y = 0; y < ch; y += 2) {
    for (let x = 0; x < cw; x += 2) {
      if (img[(y * cw + x) * 4 + 3] > 90) {
        hits.push([x / cw, y / ch]);
      }
    }
  }

  const rand = mulberry32(2027);
  // Project exact screen rectangle onto plane z = 2.0 relative to opening camera (0, 5.2, 12)
  const aspect = window.innerWidth / Math.max(1, window.innerHeight);
  const dist = 10.0;
  const { w: vw, h: vh } = visibleSizeAt(dist, aspect);
  const n = Math.min(MAX_HERO_PARTICLES, hits.length);
  const stride = hits.length / Math.max(1, n);

  for (let i = 0; i < MAX_HERO_PARTICLES; i++) {
    if (i < n) {
      const [ux, uy] = hits[Math.min(hits.length - 1, Math.floor(i * stride))];
      const sx = (rect.left + ux * rect.width) / window.innerWidth;
      const sy = (rect.top + uy * rect.height) / window.innerHeight;
      heroDustPos[i * 3 + 0] = (sx - 0.5) * vw;
      heroDustPos[i * 3 + 1] = 5.2 + (0.5 - sy) * vh;
      heroDustPos[i * 3 + 2] = 2.0 + (rand() - 0.5) * 0.08;
      // Left edge sweeps first into the maple tree canopy, with soft jitter!
      heroDustDelay[i] = clamp(ux * 0.52 + rand() * 0.14, 0, 0.72);
      heroDustSeed[i * 3 + 0] = rand();
      heroDustSeed[i * 3 + 1] = rand();
      heroDustSeed[i * 3 + 2] = rand();
      heroDustSize[i] = 2.2 + rand() * 3.6;
    } else {
      heroDustPos[i * 3 + 0] = 9999;
      heroDustPos[i * 3 + 1] = 9999;
      heroDustPos[i * 3 + 2] = 9999;
      heroDustDelay[i] = 1.0;
      heroDustSize[i] = 0;
    }
  }
  heroDustGeo.attributes.position.needsUpdate = true;
  heroDustGeo.attributes.aDelay.needsUpdate = true;
  heroDustGeo.attributes.aSeed.needsUpdate = true;
  heroDustGeo.attributes.aSize.needsUpdate = true;
}

/* ---------- Hero Serrated Leaf + Catmull-Rom 3D Flight Spline ---------- */
const heroLeafGeo = new THREE.PlaneGeometry(4.5, 4.5, 24, 24);
{
  const pos = heroLeafGeo.attributes.position;
  for (let i = 0; i < pos.count; i++) {
    const x = pos.getX(i);
    const y = pos.getY(i);
    pos.setZ(i, Math.sin(x * 0.65) * 0.18 + Math.cos(y * 0.72) * 0.12 - (x * x + y * y) * 0.025);
  }
  heroLeafGeo.computeVertexNormals();
}
const heroLeafMat = new THREE.MeshBasicMaterial({
  map: heroLeafTex,
  transparent: true,
  opacity: 1,
  side: THREE.DoubleSide,
  depthWrite: false,
});
const heroLeaf = new THREE.Mesh(heroLeafGeo, heroLeafMat);
heroLeaf.renderOrder = 6;
worldScene.add(heroLeaf);

const heroLeafSpline = new THREE.CatmullRomCurve3([
  new THREE.Vector3(-4.2, 3.8, -1.8), // Emerges organically out of the red maple canopy
  new THREE.Vector3(-1.8, 6.2, 1.4),  // Sweeps up across open sunlit sky
  new THREE.Vector3(-0.35, 6.6, 2.3), // Hovers crisply left-of-center beside "+ Read More"
  new THREE.Vector3(0.4, 5.4, 0.8),   // Banks rightward
  new THREE.Vector3(1.8, 2.2, -2.8),  // Dives gracefully down toward the emerald caustic horizon!
  new THREE.Vector3(2.8, 0.25, -4.6),
]);

/* ---------- Swirling Autumn Leaves drifting continuously across Chapters 01 -> 03 ---------- */
const skyLeaves = [];
const leafGeo = new THREE.PlaneGeometry(0.56, 0.56, 4, 4);
{
  const pos = leafGeo.attributes.position;
  for (let i = 0; i < pos.count; i++) {
    const x = pos.getX(i);
    const y = pos.getY(i);
    pos.setZ(i, Math.sin(x * 5) * 0.05 + y * y * 0.25);
  }
  leafGeo.computeVertexNormals();
}
const sRand = mulberry32(7777);
for (let i = 0; i < 66; i++) {
  const mat = new THREE.MeshBasicMaterial({
    map: leafTextures[i % leafTextures.length],
    transparent: true,
    opacity: 1,
    side: THREE.DoubleSide,
    depthWrite: false,
  });
  const m = new THREE.Mesh(leafGeo, mat);
  m.scale.setScalar(0.45 + sRand() * 1.15);
  worldScene.add(m);
  skyLeaves.push({
    mesh: m,
    mat,
    baseX: lerp(-10.5, 10.5, sRand()),
    baseY: lerp(-2.0, 10.5, sRand()),
    baseZ: lerp(-11.5, -2.0, sRand()),
    speed: 0.4 + sRand() * 0.72,
    phase: sRand() * Math.PI * 2,
    spin: (sRand() - 0.5) * 2.2,
  });
}

/* ==========================================================================
   Shared Horizontal World Plane (y = 0) — Koi Pond AND Mossy Autumn Shore!
   ========================================================================== */
const groundGroup = new THREE.Group();
worldScene.add(groundGroup);

const pondUniforms = {
  uTime: { value: 0 },
  uRippleWorld: { value: new THREE.Vector2(0.0, 0.0) },
  uRippleTime: { value: 10.0 },
  uHorizonFog: { value: 0.0 },
  uAlpha: { value: 1.0 },
  uTextTex: { value: submergedTextTex },
  uTextWidth: { value: 7.4 },
};

const waterMat = new THREE.ShaderMaterial({
  uniforms: pondUniforms,
  transparent: true,
  vertexShader: /* glsl */ `
    varying vec3 vWorldPos;
    void main() {
      vec4 wp = modelMatrix * vec4(position, 1.0);
      vWorldPos = wp.xyz;
      gl_Position = projectionMatrix * viewMatrix * wp;
    }
  `,
  fragmentShader: /* glsl */ `
    precision highp float;
    varying vec3 vWorldPos;
    uniform float uTime;
    uniform vec2 uRippleWorld;
    uniform float uRippleTime;
    uniform float uHorizonFog;
    uniform float uAlpha;
    uniform sampler2D uTextTex;
    uniform float uTextWidth;

    vec2 hash22(vec2 p) {
      p = vec2(dot(p, vec2(127.1, 311.7)), dot(p, vec2(269.5, 183.3)));
      return fract(sin(p) * 43758.5453123);
    }

    float voronoiEdge(vec2 uv, float t) {
      vec2 i = floor(uv);
      vec2 f = fract(uv);
      float d1 = 8.0, d2 = 8.0;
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
      vec2 p = vWorldPos.xz * 0.135;

      vec2 rp = vWorldPos.xz - uRippleWorld;
      float rDist = length(rp);
      float rippleWave = sin(rDist * 4.2 - uRippleTime * 6.4) * exp(-rDist * 0.45) * exp(-uRippleTime * 1.15);
      vec2 rDir = normalize(rp + vec2(1e-4));
      vec2 wp = vWorldPos.xz + rDir * rippleWave * 0.18;

      vec2 warp = vec2(
        sin(p.y * 6.4 + sin(p.x * 4.2 + uTime * 0.38) * 1.45 + uTime * 0.52),
        cos(p.x * 5.8 - sin(p.y * 4.8 - uTime * 0.34) * 1.35 - uTime * 0.44)
      ) * 0.088;

      float e1 = voronoiEdge((p + warp) * 4.6 + vec2(uTime * 0.08, -uTime * 0.05), uTime * 0.72);
      float e2 = voronoiEdge((p - warp * 0.65) * 7.8 + vec2(-uTime * 0.1, uTime * 0.07), uTime * 0.96 + 1.8);
      float caustic = clamp(
        pow(clamp(1.0 - e1 * 4.2, 0.0, 1.0), 2.8) +
        pow(clamp(1.0 - e2 * 4.8, 0.0, 1.0), 3.1) * 0.68,
        0.0,
        1.0
      );

      vec3 deepCol = vec3(0.02, 0.21, 0.17);
      vec3 midCol  = vec3(0.042, 0.35, 0.26);
      vec3 shallow = vec3(0.11, 0.56, 0.36);
      float shoreGlow = smoothstep(2.0, 10.5, vWorldPos.x);
      float sunSpot = smoothstep(10.0, 0.0, length(vWorldPos.xz - vec2(4.2, -2.5)));
      vec3 water = mix(deepCol, midCol, clamp(0.4 + shoreGlow * 0.45, 0.0, 1.0));
      water = mix(water, shallow, sunSpot * 0.55 + shoreGlow * 0.22);

      float patchVal = sin(p.x * 3.1 + 0.5) * cos(p.y * 3.6 - 0.8) * 0.5 + 0.5;
      water *= mix(0.76, 1.08, patchVal);

      float txtH = uTextWidth * 0.5;
      float cx = uTextWidth < 5.0 ? 0.0 : -2.6;
      vec2 tUv = vec2(
        (wp.x - (cx - uTextWidth * 0.5)) / uTextWidth,
        1.0 - (wp.y - (-txtH * 0.5)) / txtH
      );
      tUv.x += sin(wp.y * 2.2 + uTime * 1.3) * 0.008;
      tUv.y += cos(wp.x * 1.8 - uTime * 1.1) * 0.006;
      if (tUv.x > 0.0 && tUv.x < 1.0 && tUv.y > 0.0 && tUv.y < 1.0) {
        vec4 txt = texture2D(uTextTex, tUv);
        water = mix(water, mix(txt.rgb, water, 0.12), txt.a * 0.94);
      }

      vec3 limeGlow = mix(vec3(0.46, 0.86, 0.28), vec3(0.86, 1.0, 0.48), sunSpot * 0.55 + 0.2 + shoreGlow * 0.2);
      water += limeGlow * caustic * (0.44 + sunSpot * 0.42);
      water += vec3(0.55, 0.95, 0.72) * max(0.0, rippleWave) * 0.42;

      // Soft alpha fade into the actual painted sky-clouds.jpg clouds (ZERO hard horizon line!)
      float wavyZ = vWorldPos.z + sin(vWorldPos.x * 0.14) * 2.4;
      float mist = smoothstep(2.0, -24.0, wavyZ) * uHorizonFog;
      float alphaFade = (1.0 - smoothstep(-2.0, -26.0, wavyZ) * uHorizonFog) * uAlpha;
      vec3 softBlue = vec3(0.56, 0.85, 0.98);
      water = mix(water, softBlue, mist * 0.65);

      // Keep hand-tuned sRGB water palette identical on direct screen AND shoreRT -> CRT glass!
      gl_FragColor = vec4(pow(max(water, vec3(0.0)), vec3(2.2)), clamp(alphaFade, 0.0, 1.0));
      #include <colorspace_fragment>
    }
  `,
});

const waterPlane = new THREE.Mesh(new THREE.PlaneGeometry(100, 100), waterMat);
waterPlane.rotation.x = -Math.PI * 0.5;
waterPlane.position.set(6, 0, -10);
groundGroup.add(waterPlane);

function buildKoi(baseCol, spots, seed, scale) {
  const g = new THREE.Group();
  const bodyTex = createKoiTexture(baseCol, spots, seed);
  const bodyMat = new THREE.MeshBasicMaterial({ map: bodyTex });
  const finMat = new THREE.MeshBasicMaterial({
    color: baseCol, transparent: true, opacity: 0.72, side: THREE.DoubleSide,
  });
  const sh = new THREE.Mesh(
    new THREE.CircleGeometry(0.48, 20),
    new THREE.MeshBasicMaterial({ color: 0x021712, transparent: true, opacity: 0.36, depthWrite: false })
  );
  sh.rotation.x = -Math.PI * 0.5;
  sh.scale.set(1.5, 0.42, 1);
  sh.position.set(0.06, -0.02, 0.08);
  g.add(sh);

  const bodyGeo = new THREE.SphereGeometry(0.32, 18, 12);
  bodyGeo.scale(1.9, 0.28, 0.56);
  g.add(new THREE.Mesh(bodyGeo, bodyMat));

  const pFinShape = new THREE.Shape();
  pFinShape.moveTo(0, 0);
  pFinShape.quadraticCurveTo(0.22, 0.16, 0.02, 0.28);
  pFinShape.quadraticCurveTo(-0.14, 0.14, -0.06, 0);
  pFinShape.closePath();
  const pFinGeo = new THREE.ShapeGeometry(pFinShape);
  pFinGeo.rotateX(-Math.PI * 0.5);
  const finL = new THREE.Mesh(pFinGeo, finMat);
  finL.position.set(0.14, 0.01, -0.14);
  g.add(finL);
  const finR = new THREE.Mesh(pFinGeo, finMat);
  finR.scale.z = -1;
  finR.position.set(0.14, 0.01, 0.14);
  g.add(finR);

  const tailPivot = new THREE.Group();
  tailPivot.position.set(-0.52, 0.01, 0);
  const tailShape = new THREE.Shape();
  tailShape.moveTo(0, 0);
  tailShape.lineTo(-0.46, 0.28);
  tailShape.quadraticCurveTo(-0.28, 0, -0.46, -0.28);
  tailShape.closePath();
  const tGeo = new THREE.ShapeGeometry(tailShape);
  tGeo.rotateX(-Math.PI * 0.5);
  tailPivot.add(new THREE.Mesh(tGeo, finMat));
  g.add(tailPivot);

  g.scale.setScalar(scale);
  return { group: g, tailPivot };
}

const kois = [
  { base: "#f5efe6", spots: ["#d94322", "#1e1b18"], seed: 11, scale: 1.08, rx: 4.5, rz: 2.8, spd: 0.24, ph: 0.4, cx: 0.2 },
  { base: "#de5a28", spots: ["#fff6ec", "#2b1710"], seed: 22, scale: 0.98, rx: 5.2, rz: 2.3, spd: 0.20, ph: 2.2, cx: -0.4 },
  { base: "#e6b84c", spots: ["#2b2218", "#f7edd7"], seed: 33, scale: 0.92, rx: 3.6, rz: 3.0, spd: -0.22, ph: 3.8, cx: 1.0 },
  { base: "#f7f3ed", spots: ["#c73222"], seed: 44, scale: 0.85, rx: 5.6, rz: 2.7, spd: 0.17, ph: 5.1, cx: 0.4 },
  { base: "#c89f68", spots: ["#4e3f2a", "#ebdcb9"], seed: 55, scale: 0.78, rx: 4.2, rz: 2.1, spd: -0.19, ph: 1.2, cx: 1.4 },
].map((sp) => {
  const k = buildKoi(sp.base, sp.spots, sp.seed, sp.scale);
  k.group.position.y = 0.04;
  groundGroup.add(k.group);
  return { ...k, ...sp };
});

const blossoms = [];
const bRand = mulberry32(3141);
const blossomGeo = new THREE.PlaneGeometry(0.75, 0.75);
blossomGeo.rotateX(-Math.PI * 0.5);
const blossomMat = new THREE.MeshBasicMaterial({ map: blossomTex, transparent: true, depthWrite: false });
for (let i = 0; i < 14; i++) {
  const b = new THREE.Mesh(blossomGeo, blossomMat);
  const bx = lerp(-5.5, 11.2, bRand());
  const bz = lerp(-4.2, 4.2, bRand());
  b.position.set(bx, 0.09, bz);
  b.scale.setScalar(0.72 + bRand() * 0.42);
  groundGroup.add(b);
  blossoms.push({ mesh: b, bx, bz, ph: bRand() * Math.PI * 2, spin: (bRand() - 0.5) * 0.25 });
}

const pondLeaves = [
  { x: 1.4, z: 2.2, s: 2.15, r: 0.4, ti: 0 },
  { x: 3.1, z: 2.4, s: 2.45, r: -0.6, ti: 1 },
  { x: 5.5, z: 2.1, s: 2.25, r: 0.9, ti: 2 },
  { x: 5.8, z: -2.6, s: 1.45, r: -1.1, ti: 3 },
  { x: -4.9, z: -2.4, s: 1.35, r: 0.6, ti: 1 },
  { x: 7.4, z: -0.8, s: 1.5, r: 1.2, ti: 0 },
  { x: 8.6, z: 1.6, s: 1.65, r: -0.4, ti: 2 },
].map((d, i) => {
  const g = new THREE.PlaneGeometry(d.s, d.s);
  g.rotateX(-Math.PI * 0.5);
  const m = new THREE.Mesh(g, new THREE.MeshBasicMaterial({ map: leafTextures[d.ti], transparent: true, depthWrite: false }));
  m.position.set(d.x, 0.11, d.z);
  m.rotation.y = d.r;
  groundGroup.add(m);
  return { mesh: m, bx: d.x, bz: d.z, br: d.r, ph: i * 1.4 };
});

/* ---------- Autumn Shore Bank, Rocks & Parchment directly on y = 0 at x = +14.5 ---------- */
const SHORE_X = 14.5;
const shoreGeo = new THREE.PlaneGeometry(18.5, 10.6);
shoreGeo.rotateX(-Math.PI * 0.5);
const shoreOverlay = new THREE.Mesh(
  shoreGeo,
  new THREE.MeshBasicMaterial({ map: shoreOverlayTex, transparent: true, depthWrite: false })
);
shoreOverlay.position.set(SHORE_X, 0.05, 0);
groundGroup.add(shoreOverlay);

const parchmentGeo = new THREE.PlaneGeometry(4.65, 5.82, 22, 22);
parchmentGeo.rotateX(-Math.PI * 0.5);
{
  const pos = parchmentGeo.attributes.position;
  for (let i = 0; i < pos.count; i++) {
    pos.setY(i, Math.sin(pos.getX(i) * 0.45) * 0.04 + Math.cos(pos.getZ(i) * 0.4) * 0.03);
  }
  parchmentGeo.computeVertexNormals();
}
const parchmentShadowGeo = new THREE.PlaneGeometry(4.78, 5.95);
parchmentShadowGeo.rotateX(-Math.PI * 0.5);
const parchmentShadow = new THREE.Mesh(
  parchmentShadowGeo,
  new THREE.MeshBasicMaterial({ color: 0x261005, transparent: true, opacity: 0.3, depthWrite: false })
);
parchmentShadow.position.set(SHORE_X + 0.14, 0.08, 0.16);
parchmentShadow.rotation.y = 0.22;
groundGroup.add(parchmentShadow);

const parchmentMesh = new THREE.Mesh(
  parchmentGeo,
  new THREE.MeshBasicMaterial({ map: parchmentTex, transparent: true, depthWrite: true })
);
parchmentMesh.position.set(SHORE_X + 0.05, 0.14, 0);
parchmentMesh.rotation.y = 0.22;
groundGroup.add(parchmentMesh);

[
  { x: -2.25, z: -2.65, sx: 0.85, sy: 0.52, sz: 0.56, rot: 0.5, seed: 501 },
  { x: 2.58, z: -1.52, sx: 1.12, sy: 0.65, sz: 0.78, rot: -0.4, seed: 502 },
  { x: 3.65, z: 1.55, sx: 1.18, sy: 0.68, sz: 0.74, rot: 0.8, seed: 503 },
  { x: -3.35, z: -1.55, sx: 0.62, sy: 0.36, sz: 0.44, rot: 1.1, seed: 504 },
  { x: 3.0, z: 3.15, sx: 1.05, sy: 0.55, sz: 0.68, rot: 0.2, seed: 505 },
].forEach((rk) => {
  const m = new THREE.Mesh(
    new THREE.IcosahedronGeometry(0.75, 1),
    new THREE.MeshStandardMaterial({ map: createRockTexture(rk.seed), roughness: 0.9, metalness: 0.02, flatShading: true })
  );
  m.position.set(SHORE_X + rk.x, 0.22, rk.z);
  m.scale.set(rk.sx, rk.sy, rk.sz);
  m.rotation.set(0.15, rk.rot, 0.1);
  groundGroup.add(m);

  const shGeo = new THREE.CircleGeometry(0.75, 18);
  shGeo.rotateX(-Math.PI * 0.5);
  const sh = new THREE.Mesh(
    shGeo,
    new THREE.MeshBasicMaterial({ color: 0x241206, transparent: true, opacity: 0.28, depthWrite: false })
  );
  sh.position.set(SHORE_X + rk.x + 0.14, 0.09, rk.z + 0.18);
  sh.scale.set(rk.sx * 1.05, 1, rk.sz * 1.05);
  groundGroup.add(sh);
});

[
  { x: -4.9, z: 2.2, s: 0.72, map: blossomTex, r: 0.2 },
  { x: -3.8, z: 0.4, s: 0.62, map: blossomTex, r: 0.9 },
  { x: 1.65, z: 2.85, s: 1.45, map: leafTextures[0], r: 0.55 },
  { x: -2.85, z: -2.02, s: 1.12, map: leafTextures[2], r: -0.8 },
].forEach((a) => {
  const g = new THREE.PlaneGeometry(a.s, a.s);
  g.rotateX(-Math.PI * 0.5);
  const m = new THREE.Mesh(g, new THREE.MeshBasicMaterial({ map: a.map, transparent: true, depthWrite: false }));
  m.position.set(SHORE_X + a.x, 0.18, a.z);
  m.rotation.y = a.r;
  groundGroup.add(m);
});

/* ==========================================================================
   Offscreen RenderTarget + Lamp-Lit Retro CRT Desk Scene
   ========================================================================== */
const shoreRT = new THREE.WebGLRenderTarget(1440, 900, {
  minFilter: THREE.LinearFilter,
  magFilter: THREE.LinearFilter,
});

const deskScene = new THREE.Scene();
deskScene.background = new THREE.Color("#070907");
const deskCamera = new THREE.PerspectiveCamera(FOV, window.innerWidth / window.innerHeight, 0.1, 100);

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

const wallMesh = new THREE.Mesh(
  new THREE.PlaneGeometry(34, 18),
  new THREE.MeshStandardMaterial({ map: wallTex, roughness: 0.92, metalness: 0.02 })
);
wallMesh.position.set(0, 2.0, -3.2);
deskScene.add(wallMesh);

const stencilMesh = new THREE.Mesh(
  new THREE.PlaneGeometry(6.6, 2.55),
  new THREE.MeshBasicMaterial({ map: stencilTex, transparent: true, depthWrite: false })
);
stencilMesh.position.set(0.0, 3.28, -3.02);
deskScene.add(stencilMesh);

const deskSlab = new THREE.Mesh(
  new THREE.BoxGeometry(34, 0.5, 8),
  new THREE.MeshStandardMaterial({ color: 0x16120e, roughness: 0.86, metalness: 0.08 })
);
deskSlab.position.set(0, -2.02, 0.5);
deskScene.add(deskSlab);

function buildCRT(opts) {
  const { w, h, d, bodyCol, screenMat, scrW, scrH, tiltY = 0, tiltZ = 0 } = opts;
  const g = new THREE.Group();
  const cab = new THREE.Mesh(
    new THREE.BoxGeometry(w, h, d),
    new THREE.MeshStandardMaterial({ color: bodyCol, roughness: 0.68, metalness: 0.08 })
  );
  cab.position.z = -d * 0.5;
  g.add(cab);
  const bezel = new THREE.Mesh(
    new THREE.PlaneGeometry(scrW + 0.24, scrH + 0.24),
    new THREE.MeshStandardMaterial({ color: 0x0e1010, roughness: 0.72 })
  );
  bezel.position.z = 0.012;
  g.add(bezel);
  const scr = new THREE.Mesh(new THREE.PlaneGeometry(scrW, scrH), screenMat);
  scr.position.z = 0.025;
  g.add(scr);
  g.rotation.y = tiltY;
  g.rotation.z = tiltZ;
  return { group: g, screen: scr };
}

const CENTER_SCR_W = 4.48;
const CENTER_SCR_H = 2.80; // exact 1.60 aspect matching 1440×900!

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
    void main() { vUv = uv; gl_Position = projectionMatrix * modelViewMatrix * vec4(position, 1.0); }
  `,
  fragmentShader: /* glsl */ `
    precision highp float;
    varying vec2 vUv;
    uniform sampler2D uShoreTex;
    uniform sampler2D uTermTex;
    uniform float uScanAmt;
    uniform float uTermFade;

    void main() {
      vec2 centered = vUv * 2.0 - 1.0;
      float bend = uScanAmt * 0.036;
      vec2 uv = vUv + centered * dot(centered, centered) * bend;

      vec3 shore = texture2D(uShoreTex, clamp(uv, 0.0, 1.0)).rgb;
      vec3 term  = texture2D(uTermTex, clamp(uv, 0.0, 1.0)).rgb;
      vec3 col = mix(shore, term, uTermFade);

      float scan = 0.5 + 0.5 * sin(uv.y * 540.0);
      col *= mix(1.0, 0.86 + 0.14 * scan, uScanAmt);

      float vig = smoothstep(1.52, 0.42, length(centered));
      col *= mix(1.0, mix(0.76, 1.05, vig), uScanAmt);

      float glare = smoothstep(0.55, 0.0, length(centered - vec2(-0.42, 0.48))) * 0.07 * uScanAmt;
      col += vec3(0.75, 0.9, 0.85) * glare;

      gl_FragColor = vec4(col, 1.0);
      #include <colorspace_fragment>
    }
  `,
});

const centerCRT = buildCRT({
  w: CENTER_SCR_W + 0.65, h: CENTER_SCR_H + 0.62, d: 1.5,
  scrW: CENTER_SCR_W, scrH: CENTER_SCR_H,
  bodyCol: 0x5c361d, screenMat: centerScreenMat,
});
centerCRT.group.position.set(0, -0.02, 0.15);
deskScene.add(centerCRT.group);

const skyCRT = buildCRT({
  w: 2.55, h: 2.15, d: 1.15, scrW: 2.08, scrH: 1.62,
  bodyCol: 0x453526, screenMat: new THREE.MeshBasicMaterial({ map: skyTex }),
  tiltY: 0.22, tiltZ: 0.04,
});
skyCRT.group.position.set(-3.95, -0.78, -0.55);
deskScene.add(skyCRT.group);

const topLeftCRT = buildCRT({
  w: 2.1, h: 1.65, d: 1.05, scrW: 1.72, scrH: 1.24,
  bodyCol: 0xb7a78d, screenMat: new THREE.MeshBasicMaterial({ map: shoreRT.texture }),
  tiltY: 0.16, tiltZ: -0.06,
});
topLeftCRT.group.position.set(-2.35, 1.48, -1.45);
deskScene.add(topLeftCRT.group);

const topRightCRT = buildCRT({
  w: 2.15, h: 1.65, d: 1.05, scrW: 1.76, scrH: 1.24,
  bodyCol: 0xb83822, screenMat: new THREE.MeshBasicMaterial({ map: hillTex }),
  tiltY: -0.18, tiltZ: 0.03,
});
topRightCRT.group.position.set(2.45, 1.48, -1.35);
deskScene.add(topRightCRT.group);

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
const rightPondCRT = buildCRT({
  w: 3.15, h: 2.25, d: 1.18, scrW: 2.58, scrH: 1.72,
  bodyCol: 0x26211c, screenMat: miniPondMat, tiltY: -0.22,
});
rightPondCRT.group.position.set(4.15, -0.68, -0.45);
deskScene.add(rightPondCRT.group);

[0xd8c8a8, 0x3b4d4f, 0x6b2c20].forEach((col, i) => {
  const bk = new THREE.Mesh(
    new THREE.BoxGeometry(2.35 - i * 0.12, 0.34, 1.4),
    new THREE.MeshStandardMaterial({ color: col, roughness: 0.88 })
  );
  bk.position.set(2.45, -0.05 + i * 0.34, -1.25);
  deskScene.add(bk);
});

const kbGroup = new THREE.Group();
kbGroup.position.set(1.65, -1.62, 1.58);
kbGroup.rotation.x = 0.16;
kbGroup.rotation.y = -0.06;
kbGroup.add(new THREE.Mesh(
  new THREE.BoxGeometry(3.25, 0.24, 1.12),
  new THREE.MeshStandardMaterial({ color: 0xa79a82, roughness: 0.8 })
));
const keyMatLight = new THREE.MeshStandardMaterial({ color: 0xe6dcc8, roughness: 0.7 });
const keyMatDark = new THREE.MeshStandardMaterial({ color: 0x6d6658, roughness: 0.75 });
const keyMatAccent = new THREE.MeshStandardMaterial({ color: 0xd94e2a, roughness: 0.65 });
const keyGeo = new THREE.BoxGeometry(0.16, 0.08, 0.16);
for (let r = 0; r < 4; r++) {
  for (let c = 0; c < 13; c++) {
    const key = new THREE.Mesh(keyGeo, r === 0 && c === 0 ? keyMatAccent : c === 0 || c === 12 ? keyMatDark : keyMatLight);
    key.position.set(-1.32 + c * 0.22, 0.14, -0.34 + r * 0.22);
    kbGroup.add(key);
  }
}
deskScene.add(kbGroup);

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
  const bulb = new THREE.Mesh(new THREE.SphereGeometry(0.14, 12, 12), new THREE.MeshBasicMaterial({ color: 0xfff3cb }));
  bulb.position.set(side * 0.34, 2.24, 0.12);
  g.add(bulb);
  g.position.set(x, -1.78, 1.15);
  return g;
}
deskScene.add(buildLamp(0xa92e1b, -5.65, 1));
deskScene.add(buildLamp(0xb8a369, 5.85, -1));

const mug = new THREE.Mesh(
  new THREE.CylinderGeometry(0.28, 0.25, 0.62, 18),
  new THREE.MeshStandardMaterial({ color: 0x8f5b3c, roughness: 0.78 })
);
mug.position.set(-4.55, -1.46, 1.35);
deskScene.add(mug);

const cup = new THREE.Mesh(
  new THREE.CylinderGeometry(0.26, 0.22, 0.56, 14),
  new THREE.MeshStandardMaterial({ color: 0xb08050, roughness: 0.85 })
);
cup.position.set(4.85, -1.49, 1.25);
deskScene.add(cup);
[0xd94e2a, 0xecd06f, 0x2c6e58, 0x5c361d].forEach((col, i) => {
  const pen = new THREE.Mesh(
    new THREE.CylinderGeometry(0.032, 0.032, 0.92, 6),
    new THREE.MeshStandardMaterial({ color: col, roughness: 0.7 })
  );
  pen.position.set(4.76 + i * 0.06, -1.16, 1.25 + (i % 2) * 0.06);
  pen.rotation.z = -0.18 + i * 0.12;
  deskScene.add(pen);
});

/* ==========================================================================
   Layout / Resize & Web Font Ready Repaint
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

  const dpr = Math.min(window.devicePixelRatio || 1, 1.5);
  shoreRT.setSize(clamp(Math.round(w * dpr), 640, 1600), clamp(Math.round(h * dpr), 640, 1200));
  heroDustUniforms.uPixelRatio.value = Math.min(window.devicePixelRatio || 1, 2);

  applyCoverUV(skyTex, 16 / 9, aspect);

  if (aspect > 16 / 9) {
    const sy = (16 / 9) / aspect;
    hillUniforms.uUvScale.value.set(1, sy);
    hillUniforms.uUvOffset.value.set(0, (1 - sy) * 0.5);
  } else {
    const sx = aspect / (16 / 9);
    hillUniforms.uUvScale.value.set(sx, 1);
    hillUniforms.uUvOffset.value.set((1 - sx) * 0.5, 0);
  }

  const narrow = aspect < 0.85;
  pondUniforms.uTextWidth.value = narrow ? 4.2 : aspect < 1.15 ? 5.8 : 7.6;
  heroLeaf.scale.setScalar(narrow ? 0.64 : aspect < 1.15 ? 0.84 : 1.0);
  parchmentMesh.scale.setScalar(narrow ? 0.72 : aspect < 1.15 ? 0.88 : 1.0);
  parchmentShadow.scale.setScalar(narrow ? 0.72 : aspect < 1.15 ? 0.88 : 1.0);

  measureCliAnchor();
  rebuildHeroDustParticles();
}
window.addEventListener("resize", syncLayout);
syncLayout();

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
    rebuildHeroDustParticles();
  });
}

/* ==========================================================================
   Input Tracking (Scroll, Pointer Parallax, World-Space Pond Ripples)
   ========================================================================== */
let targetT = 0;
let smoothT = 0;
let pointerX = 0;
let pointerY = 0;
let smoothPX = 0;
let smoothPY = 0;
const raycaster = new THREE.Raycaster();
const ndc = new THREE.Vector2();
const waterHitPlane = new THREE.Plane(new THREE.Vector3(0, 1, 0), 0);
const hitPt = new THREE.Vector3();

function readScroll() {
  targetT = clamp(window.scrollY / maxScrollY(), 0, 1);
  if (reducedMotion) smoothT = targetT;
}
window.addEventListener("scroll", readScroll, { passive: true });
readScroll();

window.addEventListener(
  "pointermove",
  (e) => {
    pointerX = (e.clientX / Math.max(1, window.innerWidth)) * 2 - 1;
    pointerY = (e.clientY / Math.max(1, window.innerHeight)) * 2 - 1;
  },
  { passive: true }
);

window.addEventListener("pointerdown", (e) => {
  if (activeModal) return;
  if (smoothT > 0.40 && smoothT < 0.64) {
    ndc.set(
      (e.clientX / Math.max(1, window.innerWidth)) * 2 - 1,
      -(e.clientY / Math.max(1, window.innerHeight)) * 2 + 1
    );
    raycaster.setFromCamera(ndc, worldCamera);
    if (raycaster.ray.intersectPlane(waterHitPlane, hitPt)) {
      pondUniforms.uRippleWorld.value.set(hitPt.x, hitPt.z);
      pondUniforms.uRippleTime.value = 0.0;
    }
  }
});

/* ==========================================================================
   Main Render Loop — One Continuous 3D Camera Story
   ========================================================================== */
let lastTime = performance.now();
let elapsed = 0;
let lastTermDraw = -1;
let rafId = 0;
let paused = document.hidden;
const tmpPos = new THREE.Vector3();

function renderFrame(now) {
  if (paused) return;
  rafId = requestAnimationFrame(renderFrame);

  const dt = Math.min(0.05, Math.max(0.001, (now - lastTime) * 0.001));
  lastTime = now;
  elapsed += dt;

  if (reducedMotion) {
    smoothT = targetT;
    smoothPX = 0;
    smoothPY = 0;
  } else {
    const k = 1 - Math.exp(-5.0 * dt);
    smoothT += (targetT - smoothT) * k;
    smoothPX += (pointerX - smoothPX) * (1 - Math.exp(-4.5 * dt));
    smoothPY += (pointerY - smoothPY) * (1 - Math.exp(-4.5 * dt));
  }

  const t = smoothT;
  const aspect = window.innerWidth / Math.max(1, window.innerHeight);

  updateUI(t);

  pondUniforms.uTime.value = elapsed;
  pondUniforms.uRippleTime.value += dt;
  heroDustUniforms.uTime.value = elapsed;

  if (t > 0.85 && Math.floor(elapsed * 2.2) !== lastTermDraw) {
    lastTermDraw = Math.floor(elapsed * 2.2);
    redrawDeskTerminal(deskTerm, elapsed);
  }

  /* ----------------------------------------------------------------------
     Unified Continuous Camera Choreography (t ∈ [0, 0.73])
     ---------------------------------------------------------------------- */
  const rise = sstep(0.05, 0.24, t);               // Lift upward past maple canopy inside shared sky
  const pitchDown = sstep(0.28, 0.46, t);          // Tilt 0° -> -90° from sky horizon to emerald pond
  const shorePan = sstep(0.57, 0.72, t);           // Lateral drone pan across ONE y=0 water+shore plane
  const parallaxAmt = 1 - sstep(0.68, 0.725, t);   // Smoothly damp to exact 0 before CRT handoff!

  const camX =
    lerp(0.0, SHORE_X, shorePan) +
    smoothPX * 0.34 * parallaxAmt * (1 - 0.55 * shorePan);
  const camY =
    lerp(lerp(5.2 + rise * 2.0, 11.4, pitchDown), 10.6, shorePan) +
    Math.sin(shorePan * Math.PI) * 1.0 -
    smoothPY * 0.14 * parallaxAmt;
  const camZ = lerp(lerp(12.0, 0.08, pitchDown), 0.06, shorePan);

  const lookX = lerp(0.0, SHORE_X, shorePan);
  const lookY = lerp(lerp(5.2 + rise * 2.6, 0.0, pitchDown), 0.0, shorePan);
  const lookZ = lerp(lerp(-18.0, 0.0, pitchDown), 0.0, shorePan);

  worldCamera.position.set(camX, camY, camZ);
  worldCamera.lookAt(lookX, lookY, lookZ);

  // Shared sky backdrop stands behind hill, maple canopy, AND misty ocean horizon!
  skyBackdrop.visible = t < 0.48;
  if (skyBackdrop.visible) {
    skyBackdrop.position.set(0, lerp(5.2 + rise * 2.4, 8.2, pitchDown), -24);
    const skySz = visibleSizeAt(Math.max(12, camZ + 24), aspect);
    skyBackdrop.scale.set(skySz.w * 1.42, skySz.h * 1.42, 1);
  }

  // Chroma-keyed maple tree & hill fade smoothly behind cumulus ridge BEFORE water appears (zero overlap!)
  const hillFade = 1 - sstep(0.145, 0.225, t);
  hillLayer.visible = hillFade > 0.004;
  if (hillLayer.visible) {
    hillUniforms.uOpacity.value = hillFade;
    hillLayer.position.set(0, 5.2 - rise * 1.35, 1.0);
    hillLayer.rotation.set(0, 0, 0);
    const hillSz = visibleSizeAt(11.0, aspect);
    hillLayer.scale.set(hillSz.w * 1.12, hillSz.h * 1.12, 1);
  }

  // Wind-blown hero title dust particles sweep straight into the maple canopy!
  const dustActive = !reducedMotion && t > 0.004 && t < 0.165;
  heroDustPoints.visible = dustActive;
  if (dustActive) {
    heroDustUniforms.uProgress.value = sstep(0.006, 0.145, t);
    heroDustUniforms.uOpacity.value = sstep(0.004, 0.018, t) * (1 - sstep(0.125, 0.165, t));
  }

  // Deeply serrated hero maple leaf rides a single Catmull-Rom 3D spline from tree -> center -> pond!
  const leafT = sstep(0.13, 0.44, t);
  heroLeaf.visible = t > 0.135 && t < 0.455;
  if (heroLeaf.visible) {
    heroLeafSpline.getPoint(leafT, tmpPos);
    heroLeafMat.opacity = sstep(0.135, 0.18, t) * (1 - sstep(0.39, 0.45, t));
    heroLeaf.position.set(
      tmpPos.x + Math.sin(elapsed * 0.65) * 0.1,
      tmpPos.y + Math.cos(elapsed * 0.55) * 0.08,
      tmpPos.z
    );
    heroLeaf.lookAt(worldCamera.position);
    const diveBank = sstep(0.28, 0.43, t);
    heroLeaf.rotateX(lerp(0.28, 0.0, sstep(0.09, 0.22, t)) + diveBank * 0.95 + smoothPY * 0.12);
    heroLeaf.rotateY(lerp(-0.32, 0.0, sstep(0.09, 0.22, t)) + smoothPX * 0.18);
    heroLeaf.rotateZ(lerp(-0.22, -0.05, sstep(0.09, 0.22, t)) + diveBank * 0.48);
  }

  // Continuous autumn leaves swirl off the tree into the sky and drift down toward the pond
  const skyLeafVis = 1 - sstep(0.36, 0.45, t);
  for (let i = 0; i < skyLeaves.length; i++) {
    const l = skyLeaves[i];
    l.mesh.visible = skyLeafVis > 0.01;
    if (!l.mesh.visible) continue;
    l.mat.opacity = skyLeafVis;
    const ux = ((l.baseX + elapsed * l.speed * 1.2 + 11) % 22) - 11;
    l.mesh.position.set(
      ux,
      l.baseY + Math.sin(elapsed * 1.2 + l.phase) * 0.5 + (ux + 11) * 0.08 - pitchDown * 2.5,
      l.baseZ
    );
    l.mesh.rotation.set(
      Math.sin(elapsed * 1.4 + l.phase) * 0.7,
      elapsed * l.spin * 0.65,
      Math.cos(elapsed * 1.1 + l.phase) * 0.9
    );
  }

  // Horizontal y=0 pond + mossy shore fade gently in as sky clears, with zero horizon cut!
  pondUniforms.uHorizonFog.value = 1 - sstep(0.37, 0.47, t);
  pondUniforms.uAlpha.value = sstep(0.255, 0.315, t);
  groundGroup.visible = t > 0.255;
  if (groundGroup.visible) {
    for (let i = 0; i < kois.length; i++) {
      const k = kois[i];
      const a = elapsed * k.spd + k.ph;
      const nx = k.cx + Math.cos(a) * k.rx;
      const nz = Math.sin(a * 1.15) * k.rz;
      const dx = -Math.sin(a) * k.rx * k.spd;
      const dz = Math.cos(a * 1.15) * k.rz * 1.15 * k.spd;
      k.group.position.x = nx;
      k.group.position.z = nz;
      k.group.rotation.y = -Math.atan2(dz, dx);
      k.tailPivot.rotation.y = Math.sin(elapsed * 6.2 + k.ph) * 0.36;
    }
    for (let i = 0; i < blossoms.length; i++) {
      const b = blossoms[i];
      b.mesh.position.x = b.bx + Math.sin(elapsed * 0.45 + b.ph) * 0.16;
      b.mesh.position.z = b.bz + Math.cos(elapsed * 0.38 + b.ph) * 0.12;
      b.mesh.rotation.y = b.ph + elapsed * b.spin;
    }
    for (let i = 0; i < pondLeaves.length; i++) {
      const pl = pondLeaves[i];
      pl.mesh.position.x = pl.bx + Math.sin(elapsed * 0.32 + pl.ph) * 0.14;
      pl.mesh.position.z = pl.bz + Math.cos(elapsed * 0.28 + pl.ph) * 0.08;
      pl.mesh.rotation.y = pl.br + Math.sin(elapsed * 0.4 + pl.ph) * 0.06;
    }
  }

  /* ----------------------------------------------------------------------
     Zero-Pop Color-Matched CRT Glass Pull-Back (t >= 0.73)
     ---------------------------------------------------------------------- */
  if (t < 0.73) {
    renderer.setRenderTarget(null);
    renderer.render(worldScene, worldCamera);
  } else {
    skyBackdrop.visible = false;
    hillLayer.visible = false;
    heroLeaf.visible = false;
    heroDustPoints.visible = false;
    renderer.setRenderTarget(shoreRT);
    renderer.render(worldScene, worldCamera);
    renderer.setRenderTarget(null);

    const zMatchH = CENTER_SCR_H / (2 * Math.tan(FOV_RAD * 0.5));
    const zMatchW = CENTER_SCR_W / (2 * Math.tan(FOV_RAD * 0.5) * aspect);
    const zMatch = 0.175 + Math.min(zMatchH, zMatchW) * 0.996;
    const zFinal = aspect < 0.85 ? 16.5 : aspect < 1.15 ? 13.8 : 12.2;

    const pull = sstep(0.75, 0.955, t);
    crtUniforms.uScanAmt.value = sstep(0.73, 0.815, t);
    crtUniforms.uTermFade.value = sstep(0.88, 0.945, t);

    deskCamera.position.set(
      smoothPX * 0.42 * pull,
      lerp(-0.02, 0.25, pull) + Math.sin(pull * Math.PI) * 0.35 - smoothPY * 0.2 * pull,
      lerp(zMatch, zFinal, pull)
    );
    deskCamera.lookAt(0, lerp(-0.02, -0.45, pull), 0);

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
