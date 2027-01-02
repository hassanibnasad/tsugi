(() => {
  "use strict";

  const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;

  /* ------------------------------------------------------------------------
     Install Commands (verbatim from README.md)
     ------------------------------------------------------------------------ */
  const INSTALL_CMDS = {
    ps: "irm https://raw.githubusercontent.com/hassanibnasad/tsugi/main/install.ps1 | iex",
    sh: "curl -fsSL https://raw.githubusercontent.com/hassanibnasad/tsugi/main/install.sh | sh",
    cmd: 'powershell -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/hassanibnasad/tsugi/main/install.ps1 | iex"',
    scoop: "scoop bucket add tsugi https://github.com/hassanibnasad/tsugi\nscoop install tsugi",
    cargo: "git clone https://github.com/hassanibnasad/tsugi.git\ncd tsugi\ncargo build --release",
  };

  /* ------------------------------------------------------------------------
     Case Study / Interactive Demo Reel Data (accurate Tsugi v0.4.0 facts)
     ------------------------------------------------------------------------ */
  const CASES = {
    rebase: {
      kicker: "01 / REBASE RECOVERY",
      title: "Interrupted rebase conflict",
      cmd: 'tsugi fix "my rebase failed with conflicts"',
      latency: "~0.4s · LOCAL SLM",
      note: "Illustrative replay matching Tsugi's Layer 1–4 pipeline and grammars/tsugi_plan.gbnf.",
      lines: [
        ["muted", "[probe.rs · 7ms]     state=REBASE_IN_PROGRESS  conflicts=1  dirty=2  branch=feat/auth"],
        ["muted", "[daemon.rs]          llama-server warm (tsugi-1.5b-q8_0.gguf, mmap, q8_0 KV)"],
        ["gold",  "[engine.rs]          grammar=tsugi_plan.gbnf  risk_tier=MUTATING_SAFE"],
        ["muted", "[guardrail.rs]       protected-branch check OK · shell check OK"],
        ["gold",  "[safety_vault.rs]    3-parent snapshot pinned → refs/tsugi/snapshots/20270102-r9a"],
        ["cmd",   "  1/2  git stash push -u -m 'pre-rebase snapshot'"],
        ["cmd",   "  2/2  git rebase origin/main"],
        ["ok",    "✓ Resolved cleanly. Roll back anytime with: tsugi undo"],
      ],
      undo: [
        ["gold",  "$ tsugi undo"],
        ["muted", "[safety_vault.rs]    reading snapshot from ~/.tsugi/ledger.sqlite"],
        ["cmd",   "  restore HEAD         → refs/heads/feat/auth"],
        ["cmd",   "  restore branch tips  → local refs verified"],
        ["cmd",   "  restore worktree     → uncommitted files + conflict metadata"],
        ["ok",    "✓ Restored to exact pre-fix state."],
      ],
      json: {
        root_cause: "Interrupted rebase against updated origin/main with uncommitted working tree edits",
        risk_tier: "MUTATING_SAFE",
        execution_steps: [
          { cmd: "git stash push -u -m 'pre-rebase snapshot'", explanation: "Protect dirty and untracked files before replay", requires_confirmation: false },
          { cmd: "git rebase origin/main", explanation: "Replay feature commits onto updated upstream", requires_confirmation: false },
        ],
        rollback_cmd: "git rebase --abort",
      },
      vault: [
        "SNAPSHOT REF      refs/tsugi/snapshots/20270102-r9a",
        "COMMIT PARENTS    3 (HEAD, index tree, untracked tree)",
        "METADATA          MERGE_HEAD / rebase-merge/ captured",
        "BRANCH TIPS       all local refs/heads/* pinned",
        "AUDIT LEDGER      ~/.tsugi/ledger.sqlite",
      ].join("\n"),
    },

    detached: {
      kicker: "02 / TIER-0 FAST-PATH",
      title: "Detached HEAD with commits",
      cmd: "tsugi fix",
      latency: "1.4ms · ZERO LLM",
      note: "Handled deterministically by tier0.rs (80+ patterns) without loading model weights.",
      lines: [
        ["muted", "[probe.rs · 4ms]     state=DETACHED_HEAD  head=8f2c1a9  ahead_of_main=2"],
        ["gold",  "[tier0.rs · 1.4ms]   pattern hit: detached_head_with_commits"],
        ["muted", "[inference_router]   LLM skipped — deterministic fast-path"],
        ["gold",  "[safety_vault.rs]    snapshot pinned → refs/tsugi/snapshots/20270102-d2k"],
        ["cmd",   "  1/1  git switch -c rescued/8f2c1a9"],
        ["ok",    "✓ 2 commits anchored safely on rescued/8f2c1a9."],
      ],
      undo: [
        ["gold",  "$ tsugi undo"],
        ["cmd",   "  git update-ref --no-deref HEAD 8f2c1a9"],
        ["ok",    "✓ Restored detached HEAD 8f2c1a9."],
      ],
      json: {
        root_cause: "HEAD is detached with 2 commits unreachable from any local branch",
        risk_tier: "MUTATING_SAFE",
        execution_steps: [
          { cmd: "git switch -c rescued/8f2c1a9", explanation: "Attach a branch at HEAD so commits survive GC", requires_confirmation: false },
        ],
        rollback_cmd: "git update-ref --no-deref HEAD 8f2c1a9",
      },
      vault: [
        "SNAPSHOT REF      refs/tsugi/snapshots/20270102-d2k",
        "DETACHED ROLLBACK git update-ref --no-deref HEAD 8f2c1a9",
        "LLM CALL          NONE (Tier-0 deterministic hit)",
        "LATENCY           <2ms",
      ].join("\n"),
    },

    protected: {
      kicker: "03 / GUARDRAIL LOCK",
      title: "Force-push on protected main",
      cmd: 'tsugi fix --yes "force push main"',
      latency: "6ms · BLOCKED",
      note: "Hard-blocks force-push/force-delete on main, master, and release/* in guardrail.rs.",
      lines: [
        ["muted", "[probe.rs · 5ms]     branch=main (protected)  diverged=+1/-3"],
        ["err",   "[guardrail.rs]       BLOCKED: force-push targeting protected branch 'main'"],
        ["muted", "                     protected patterns: main, master, release/*"],
        ["muted", "                     feature branches rewrite --force → --force-with-lease"],
        ["gold",  "  override           requires allow_protected_branch_rewrite: true"],
        ["ok",    "✓ Zero mutations executed. Remote history untouched."],
      ],
      undo: [
        ["muted", "$ tsugi undo"],
        ["ok",    "Nothing to roll back — halted pre-execution."],
      ],
      json: {
        root_cause: "Requested force-push targets protected branch 'main'",
        risk_tier: "HISTORY_REWRITE",
        execution_steps: [
          { cmd: "git status --short --branch", explanation: "Halted unsafe rewrite; open a PR from a feature branch instead", requires_confirmation: true },
        ],
        rollback_cmd: "none (blocked pre-execution)",
      },
      vault: [
        "STATUS            HALTED BEFORE SNAPSHOT",
        "PROTECTED REFS    main, master, release/*",
        "AUTO-CONFIRM      --yes refused without --force-dangerous",
        "SHELL SAFETY      non-git execution blocked in standard Git mode",
      ].join("\n"),
    },

    lockfile: {
      kicker: "04 / 11 CANONICAL LOCKFILES",
      title: "Deterministic lockfile regeneration",
      cmd: 'tsugi fix "resolve Cargo.lock merge conflict"',
      latency: "1.1ms + verify",
      note: "Supports Cargo.lock, package-lock.json, pnpm-lock.yaml, yarn.lock, bun.lock, bun.lockb, poetry.lock, Pipfile.lock, uv.lock, go.sum, and Gemfile.lock.",
      lines: [
        ["muted", "[probe.rs · 6ms]     conflicts=1  path=Cargo.lock"],
        ["gold",  "[conflict_facts.rs]  canonical lockfile matched (1 of 11)"],
        ["muted", "[merge_resolver]     deterministic regen — zero LLM tokens spent"],
        ["gold",  "[safety_vault.rs]    saved :1: base, :2: ours, :3: theirs stages"],
        ["cmd",   "  1/2  git checkout --ours -- Cargo.lock"],
        ["cmd",   "  2/2  cargo generate-lockfile"],
        ["ok",    "✓ Cargo.lock regenerated cleanly. Verify check passed."],
      ],
      undo: [
        ["gold",  "$ tsugi undo"],
        ["cmd",   "  restore unmerged index stages (:1:, :2:, :3:)"],
        ["ok",    "✓ Exact conflict state restored."],
      ],
      json: {
        root_cause: "Merge conflict inside canonical lockfile Cargo.lock",
        risk_tier: "MUTATING_SAFE",
        execution_steps: [
          { cmd: "git checkout --ours -- Cargo.lock", explanation: "Clear conflict markers before regeneration", requires_confirmation: false },
          { cmd: "cargo generate-lockfile", explanation: "Regenerate coherent dependency graph from Cargo.toml", requires_confirmation: false },
        ],
        rollback_cmd: "tsugi undo",
      },
      vault: [
        "SNAPSHOT REF      refs/tsugi/snapshots/20270102-l11",
        "INDEX STAGES      :1: ancestor, :2: ours, :3: theirs",
        "LOCKFILES         11 canonical formats supported",
        "REPAIR LOOP       bounded 2..=4 iterations if build/test fails",
      ].join("\n"),
    },

    vault: {
      kicker: "05 / SAFETY VAULT",
      title: "3-parent shadow snapshots & undo",
      cmd: "tsugi undo",
      latency: "<15ms · LOCAL",
      note: "Uses git config directly so snapshots succeed even without global user.name/user.email.",
      lines: [
        ["gold",  "[safety_vault.rs]    loading latest snapshot from ledger.sqlite"],
        ["muted", "  ref                refs/tsugi/snapshots/20270102-r9a"],
        ["muted", "  parents            HEAD tree · index tree · untracked tree"],
        ["cmd",   "  1/3  restore local refs/heads/* branch tips"],
        ["cmd",   "  2/3  restore working tree & untracked files"],
        ["cmd",   "  3/3  restore conflict stages & ongoing rebase/merge metadata"],
        ["ok",    "✓ Pre-fix state restored atomically."],
      ],
      undo: [
        ["gold",  "$ tsugi history --limit 5"],
        ["muted", "  op #41  ROLLED_BACK  tsugi fix \"my rebase failed with conflicts\""],
        ["muted", "  op #40  APPLIED      tsugi split"],
        ["ok",    "✓ Snapshot retention configurable via `tsugi cleanup --days 30`."],
      ],
      json: {
        root_cause: "Atomic rollback request via tsugi undo",
        risk_tier: "MUTATING_SAFE",
        execution_steps: [
          { cmd: "git update-ref --no-deref HEAD <pre-fix-sha>", explanation: "Restore HEAD and all pinned branch tips", requires_confirmation: false },
        ],
        rollback_cmd: "none (is rollback)",
      },
      vault: [
        "SHADOW REF        refs/tsugi/snapshots/<id>",
        "GUARD HOOKS       <15ms pre-op snapshots via `tsugi guard install`",
        "LEDGER            ~/.tsugi/ledger.sqlite (operations + REPL turns)",
        "CONFIG            ~/.tsugi/config.json",
      ].join("\n"),
    },
  };

  /* ------------------------------------------------------------------------
     Helpers: Toast & Clipboard
     ------------------------------------------------------------------------ */
  const toastEl = document.getElementById("toast");
  let toastTimer = null;

  function showToast(msg) {
    if (!toastEl) return;
    toastEl.textContent = msg;
    toastEl.hidden = false;
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => {
      toastEl.hidden = true;
    }, 2200);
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
      const orig = btn.textContent;
      btn.textContent = "COPIED";
      btn.classList.add("is-copied");
      setTimeout(() => {
        btn.textContent = orig;
        btn.classList.remove("is-copied");
      }, 1500);
    }
    showToast("Copied to clipboard");
  }

  /* ------------------------------------------------------------------------
     Custom Smooth Trailing Cursor Dot (desktop fine pointer only)
     ------------------------------------------------------------------------ */
  const cursorDot = document.getElementById("cursor-dot");
  const cursorLabel = document.getElementById("cursor-label");
  const isFinePointer = window.matchMedia("(hover: hover) and (pointer: fine)").matches;

  if (isFinePointer && cursorDot && !reducedMotion) {
    document.body.classList.add("has-custom-cursor");
    let cx = -100;
    let cy = -100;
    let tx = -100;
    let ty = -100;

    window.addEventListener(
      "pointermove",
      (e) => {
        tx = e.clientX;
        ty = e.clientY;
        cursorDot.classList.add("is-ready");
      },
      { passive: true }
    );

    document.addEventListener("pointerleave", () => {
      cursorDot.classList.remove("is-ready");
    });

    function animateCursor() {
      cx += (tx - cx) * 0.2;
      cy += (ty - cy) * 0.2;
      cursorDot.style.transform = `translate3d(${cx.toFixed(1)}px, ${cy.toFixed(1)}px, 0) translate(-50%, -50%)`;
      requestAnimationFrame(animateCursor);
    }
    requestAnimationFrame(animateCursor);

    document.addEventListener("pointerover", (e) => {
      const target = e.target.closest("[data-cursor], a, button");
      if (!target) {
        cursorDot.classList.remove("is-expanded");
        if (cursorLabel) cursorLabel.textContent = "";
        return;
      }
      const label = target.dataset.cursor || "";
      if (label) {
        cursorDot.classList.add("is-expanded");
        if (cursorLabel) cursorLabel.textContent = label;
      } else {
        cursorDot.classList.remove("is-expanded");
        if (cursorLabel) cursorLabel.textContent = "";
      }
    });
  }

  /* ------------------------------------------------------------------------
     Web Audio API Ambient Sound & Animated Waveform Squiggle
     ------------------------------------------------------------------------ */
  const soundToggle = document.getElementById("sound-toggle");
  const soundLabel = document.getElementById("sound-label");
  const wavePath = document.getElementById("sound-wave-path");
  let audioCtx = null;
  let masterGain = null;
  let soundOn = false;
  let wavePhase = 0;

  function buildAmbientDrone() {
    const AudioCtx = window.AudioContext || window.webkitAudioContext;
    if (!AudioCtx) return null;
    const ctx = new AudioCtx();
    const gain = ctx.createGain();
    gain.gain.value = 0.0001;

    const filter = ctx.createBiquadFilter();
    filter.type = "lowpass";
    filter.frequency.value = 420;
    filter.Q.value = 1.2;

    /* Warm subtle Japanese-fifth harmonic bed (D2 + A2 + E3) */
    [73.42, 110.0, 164.81].forEach((freq, i) => {
      const osc = ctx.createOscillator();
      const og = ctx.createGain();
      osc.type = i === 0 ? "sine" : "triangle";
      osc.frequency.value = freq;
      og.gain.value = i === 0 ? 0.45 : i === 1 ? 0.25 : 0.1;
      osc.connect(og);
      og.connect(filter);
      osc.start();
    });

    filter.connect(gain);
    gain.connect(ctx.destination);
    return { ctx, gain };
  }

  function updateWave() {
    if (wavePath) {
      const amp = soundOn ? 5.2 : 1.1;
      wavePhase += soundOn ? 0.18 : 0.03;
      const pts = [];
      for (let x = 1; x <= 47; x += 2) {
        const y = 8 + Math.sin(x * 0.28 + wavePhase) * amp * Math.sin(((x - 1) / 46) * Math.PI);
        pts.push(`${x === 1 ? "M" : "L"}${x} ${y.toFixed(2)}`);
      }
      wavePath.setAttribute("d", pts.join(" "));
    }
    if (!reducedMotion) requestAnimationFrame(updateWave);
  }
  requestAnimationFrame(updateWave);

  soundToggle?.addEventListener("click", async () => {
    try {
      if (!audioCtx) {
        const built = buildAmbientDrone();
        if (!built) {
          showToast("Web Audio unavailable in this browser");
          return;
        }
        audioCtx = built.ctx;
        masterGain = built.gain;
      }
      if (audioCtx.state === "suspended") await audioCtx.resume();
      soundOn = !soundOn;
      const now = audioCtx.currentTime;
      masterGain.gain.cancelScheduledValues(now);
      masterGain.gain.setTargetAtTime(soundOn ? 0.06 : 0.0001, now, 0.28);
      soundToggle.setAttribute("aria-pressed", String(soundOn));
      if (soundLabel) soundLabel.textContent = soundOn ? "SOUND" : "MUTE";
    } catch {
      showToast("Audio toggle blocked by browser");
    }
  });

  /* ------------------------------------------------------------------------
     Scroll-Velocity Perspective Tilt on Floating Showcase Plates
     ------------------------------------------------------------------------ */
  const tiltPlates = document.querySelectorAll("[data-tilt]");
  if (!reducedMotion && tiltPlates.length) {
    let lastY = window.scrollY;
    let vel = 0;

    function updatePlates() {
      const sy = window.scrollY;
      vel += (sy - lastY - vel) * 0.14;
      lastY = sy;

      const vh = window.innerHeight;
      const isMobile = window.innerWidth <= 680;
      tiltPlates.forEach((el) => {
        const rect = el.getBoundingClientRect();
        if (rect.bottom < -120 || rect.top > vh + 120) return;
        const center = (rect.top + rect.height * 0.5 - vh * 0.5) / vh;
        const dir = el.dataset.tilt === "left" ? 1 : -1;
        if (isMobile) {
          el.style.transform = `translate3d(0, ${(center * -10).toFixed(1)}px, 0)`;
          return;
        }
        const rx = Math.max(-7, Math.min(7, center * 5.5 + vel * 0.04));
        const ry = Math.max(-8, Math.min(8, dir * 3.8 + center * dir * 2.2));
        const shiftY = center * -18;
        el.style.transform = `perspective(1200px) translate3d(0, ${shiftY.toFixed(1)}px, 0) rotateX(${rx.toFixed(2)}deg) rotateY(${ry.toFixed(2)}deg)`;
      });
      requestAnimationFrame(updatePlates);
    }
    requestAnimationFrame(updatePlates);
  }

  /* ------------------------------------------------------------------------
     Scroll Reveal Observer
     ------------------------------------------------------------------------ */
  const revealEls = document.querySelectorAll("[data-scroll-reveal]");
  if (reducedMotion || !("IntersectionObserver" in window)) {
    revealEls.forEach((el) => el.classList.add("is-in"));
  } else {
    const io = new IntersectionObserver(
      (entries) => {
        entries.forEach((entry) => {
          if (entry.isIntersecting) {
            entry.target.classList.add("is-in");
            io.unobserve(entry.target);
          }
        });
      },
      { threshold: 0.16 }
    );
    revealEls.forEach((el) => io.observe(el));
  }

  /* ------------------------------------------------------------------------
     Overlay Manager (Demo Reel / Benchmarks / Command Index)
     ------------------------------------------------------------------------ */
  let openOverlayEl = null;
  let lastFocused = null;

  function openOverlay(el) {
    if (!el) return;
    lastFocused = document.activeElement;
    if (openOverlayEl && openOverlayEl !== el) openOverlayEl.hidden = true;
    el.hidden = false;
    openOverlayEl = el;
    document.body.classList.add("overlay-open");
    el.querySelector(".overlay-close")?.focus();
  }

  function closeOverlays() {
    if (!openOverlayEl) return;
    clearStreamTimers();
    openOverlayEl.hidden = true;
    openOverlayEl = null;
    document.body.classList.remove("overlay-open");
    lastFocused?.focus?.();
  }

  document.querySelectorAll("[data-close-overlay]").forEach((el) => {
    el.addEventListener("click", closeOverlays);
  });

  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape") closeOverlays();
  });

  /* ------------------------------------------------------------------------
     Interactive Case / Demo Reel Player
     ------------------------------------------------------------------------ */
  const caseOverlay = document.getElementById("case-overlay");
  const overlayKicker = document.getElementById("overlay-kicker");
  const overlayTitle = document.getElementById("overlay-title");
  const overlayNote = document.getElementById("overlay-note");
  const oconCmd = document.getElementById("ocon-cmd");
  const oconLatency = document.getElementById("ocon-latency");
  const oconTerm = document.getElementById("ocon-terminal");
  const oconJson = document.getElementById("ocon-json");
  const oconVault = document.getElementById("ocon-vault");

  let currentCase = "rebase";
  let streamTimers = [];

  function clearStreamTimers() {
    streamTimers.forEach((id) => clearTimeout(id));
    streamTimers = [];
  }

  function setViewTab(view) {
    document.querySelectorAll("[data-view-tab]").forEach((t) => {
      const active = t.dataset.viewTab === view;
      t.classList.toggle("is-active", active);
      t.setAttribute("aria-selected", String(active));
    });
    if (oconTerm) oconTerm.hidden = view !== "terminal";
    if (oconJson) oconJson.hidden = view !== "json";
    if (oconVault) oconVault.hidden = view !== "vault";
  }

  function playLines(lines) {
    if (!oconTerm) return;
    clearStreamTimers();
    oconTerm.textContent = "";
    const pushLine = ([cls, text]) => {
      const span = document.createElement("span");
      span.className = `line-${cls}`;
      span.textContent = text;
      oconTerm.appendChild(span);
    };
    if (reducedMotion) {
      lines.forEach(pushLine);
      return;
    }
    lines.forEach((item, idx) => {
      const id = setTimeout(() => pushLine(item), idx * 140);
      streamTimers.push(id);
    });
  }

  function loadCase(key) {
    const data = CASES[key];
    if (!data) return;
    currentCase = key;
    document.querySelectorAll("[data-case-tab]").forEach((t) => {
      const active = t.dataset.caseTab === key;
      t.classList.toggle("is-active", active);
      t.setAttribute("aria-selected", String(active));
    });
    if (overlayKicker) overlayKicker.textContent = data.kicker;
    if (overlayTitle) overlayTitle.textContent = data.title;
    if (overlayNote) overlayNote.textContent = data.note;
    if (oconCmd) oconCmd.textContent = data.cmd;
    if (oconLatency) oconLatency.textContent = data.latency;
    if (oconJson) oconJson.textContent = JSON.stringify(data.json, null, 2);
    if (oconVault) oconVault.textContent = data.vault;
    setViewTab("terminal");
    playLines(data.lines);
  }

  document.getElementById("play-demo-btn")?.addEventListener("click", () => {
    openOverlay(caseOverlay);
    loadCase("rebase");
  });

  document.querySelectorAll("[data-case]").forEach((btn) => {
    btn.addEventListener("click", () => {
      openOverlay(caseOverlay);
      loadCase(btn.dataset.case);
    });
  });

  document.querySelectorAll("[data-case-tab]").forEach((btn) => {
    btn.addEventListener("click", () => loadCase(btn.dataset.caseTab));
  });

  document.querySelectorAll("[data-view-tab]").forEach((btn) => {
    btn.addEventListener("click", () => setViewTab(btn.dataset.viewTab));
  });

  document.getElementById("replay-demo-btn")?.addEventListener("click", () => {
    setViewTab("terminal");
    playLines(CASES[currentCase].lines);
  });

  document.getElementById("undo-demo-btn")?.addEventListener("click", () => {
    setViewTab("terminal");
    playLines(CASES[currentCase].undo);
  });

  /* ------------------------------------------------------------------------
     Benchmarks & Command Index Overlays
     ------------------------------------------------------------------------ */
  const benchOverlay = document.getElementById("bench-overlay");
  const cmdOverlay = document.getElementById("cmd-overlay");

  document.getElementById("open-benchmarks-btn")?.addEventListener("click", () => openOverlay(benchOverlay));
  document.getElementById("open-benchmarks-nav")?.addEventListener("click", () => openOverlay(benchOverlay));
  document.getElementById("open-commands-btn")?.addEventListener("click", () => openOverlay(cmdOverlay));

  document.getElementById("copy-sha-btn")?.addEventListener("click", (e) => {
    const sha = document.getElementById("bench-sha")?.textContent?.trim();
    if (sha) copyText(sha, e.currentTarget);
  });

  document.querySelectorAll("[data-cmd-filter]").forEach((chip) => {
    chip.addEventListener("click", () => {
      const f = chip.dataset.cmdFilter;
      document.querySelectorAll("[data-cmd-filter]").forEach((c) => {
        const active = c === chip;
        c.classList.toggle("is-active", active);
        c.setAttribute("aria-selected", String(active));
      });
      document.querySelectorAll(".cmd-row").forEach((row) => {
        row.hidden = f !== "all" && row.dataset.cat !== f;
      });
    });
  });

  document.querySelectorAll(".cmd-row").forEach((row) => {
    row.addEventListener("click", () => copyText(row.dataset.copy || ""));
  });

  /* ------------------------------------------------------------------------
     Install Tabs & Copy
     ------------------------------------------------------------------------ */
  const installCmdEl = document.getElementById("install-cmd");
  document.querySelectorAll("[data-install]").forEach((tab) => {
    tab.addEventListener("click", () => {
      const key = tab.dataset.install;
      document.querySelectorAll("[data-install]").forEach((t) => {
        const active = t === tab;
        t.classList.toggle("is-active", active);
        t.setAttribute("aria-selected", String(active));
      });
      if (installCmdEl && INSTALL_CMDS[key]) {
        installCmdEl.textContent = INSTALL_CMDS[key];
      }
    });
  });

  document.getElementById("copy-install-btn")?.addEventListener("click", (e) => {
    if (installCmdEl) copyText(installCmdEl.textContent.trim(), e.currentTarget);
  });
})();
