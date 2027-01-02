(() => {
  "use strict";

  const root = document.documentElement;

  /* ------------------------------------------------------------------------
     Install Snippets (verbatim from README.md)
     ------------------------------------------------------------------------ */
  const INSTALL_CMDS = {
    ps: "irm https://raw.githubusercontent.com/hassanibnasad/tsugi/main/install.ps1 | iex",
    sh: "curl -fsSL https://raw.githubusercontent.com/hassanibnasad/tsugi/main/install.sh | sh",
    cmd: 'powershell -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/hassanibnasad/tsugi/main/install.ps1 | iex"',
    scoop: "scoop bucket add tsugi https://github.com/hassanibnasad/tsugi\nscoop install tsugi",
    cargo: "git clone https://github.com/hassanibnasad/tsugi.git\ncd tsugi\ncargo build --release",
  };

  /* ------------------------------------------------------------------------
     Interactive Simulator Data (grounded in tsugi_plan.gbnf & repo layers)
     ------------------------------------------------------------------------ */
  const SCENARIOS = {
    rebase: {
      command: 'tsugi fix "my rebase failed with conflicts"',
      latency: "~0.4s · LOCAL SLM",
      sourceNote: "Illustrative replay matching Layer 1–4 pipeline & tsugi_plan.gbnf",
      lines: [
        { cls: "muted", text: "[probe.rs · 7ms]      state=REBASE_IN_PROGRESS  conflicts=1  dirty=2  branch=feat/auth" },
        { cls: "muted", text: "[daemon.rs]           llama-server warm (tsugi-1.5b-q8_0.gguf, mmap, q8_0 KV)" },
        { cls: "gold",  text: "[engine.rs]           grammar=tsugi_plan.gbnf  risk_tier=MUTATING_SAFE" },
        { cls: "muted", text: "[guardrail.rs]        protected-branch check OK  shell-injection check OK" },
        { cls: "gold",  text: "[safety_vault.rs]     3-parent snapshot pinned -> refs/tsugi/snapshots/20270101-r9a" },
        { cls: "cmd",   text: "  1/2  git stash push -u -m 'tsugi pre-rebase snapshot'" },
        { cls: "cmd",   text: "  2/2  git rebase origin/main" },
        { cls: "ok",    text: "✓ Resolved cleanly. Undo anytime with: tsugi undo" },
      ],
      undoLines: [
        { cls: "gold",  text: "$ tsugi undo" },
        { cls: "muted", text: "[safety_vault.rs]     reading latest snapshot from ledger.sqlite..." },
        { cls: "cmd",   text: "  restore HEAD         -> refs/heads/feat/auth" },
        { cls: "cmd",   text: "  restore branch tips  -> 4 local refs verified" },
        { cls: "cmd",   text: "  restore worktree     -> 2 uncommitted files + conflict metadata" },
        { cls: "ok",    text: "✓ Repository restored to exact pre-fix state." },
      ],
      json: {
        root_cause: "Interrupted rebase against updated origin/main with uncommitted working tree edits",
        risk_tier: "MUTATING_SAFE",
        execution_steps: [
          {
            cmd: "git stash push -u -m 'pre-rebase snapshot'",
            explanation: "Protect dirty and untracked working tree changes before replaying commits",
            requires_confirmation: false,
          },
          {
            cmd: "git rebase origin/main",
            explanation: "Replay local feature commits onto updated upstream base",
            requires_confirmation: false,
          },
        ],
        rollback_cmd: "git rebase --abort",
      },
      vault: [
        "SNAPSHOT REF     refs/tsugi/snapshots/20270101-r9a",
        "COMMIT PARENTS   3 (HEAD, index tree, untracked tree)",
        "CAPTURED STATE   MERGE_HEAD / rebase-merge/ metadata",
        "BRANCH TIPS      refs/heads/main, refs/heads/feat/auth",
        "AUDIT LEDGER     ~/.tsugi/ledger.sqlite (WAL + busy_timeout)",
        "IDENTITY LOOKUP  git config --get-regexp ^user\\.(name|email)$",
      ].join("\n"),
    },

    detached: {
      command: "tsugi fix",
      latency: "1.4ms · TIER-0",
      sourceNote: "Handled deterministically by tier0.rs — zero LLM invocation",
      lines: [
        { cls: "muted", text: "[probe.rs · 4ms]      state=DETACHED_HEAD  head=8f2c1a9  ahead_of_main=2" },
        { cls: "gold",  text: "[tier0.rs · 1.4ms]    matched pattern #12: detached_head_with_commits" },
        { cls: "muted", text: "[inference_router]    LLM skipped (deterministic fast-path hit)" },
        { cls: "gold",  text: "[safety_vault.rs]     snapshot pinned -> refs/tsugi/snapshots/20270101-d2k" },
        { cls: "cmd",   text: "  1/1  git switch -c rescued/8f2c1a9" },
        { cls: "ok",    text: "✓ Your 2 commits are now anchored on branch rescued/8f2c1a9." },
      ],
      undoLines: [
        { cls: "gold",  text: "$ tsugi undo" },
        { cls: "cmd",   text: "  git update-ref --no-deref HEAD 8f2c1a9" },
        { cls: "ok",    text: "✓ Restored detached HEAD 8f2c1a9 cleanly." },
      ],
      json: {
        root_cause: "HEAD is detached with 2 commits not reachable from any local branch",
        risk_tier: "MUTATING_SAFE",
        execution_steps: [
          {
            cmd: "git switch -c rescued/8f2c1a9",
            explanation: "Create and attach a branch at current HEAD so commits cannot be garbage-collected",
            requires_confirmation: false,
          },
        ],
        rollback_cmd: "git update-ref --no-deref HEAD 8f2c1a9",
      },
      vault: [
        "SNAPSHOT REF     refs/tsugi/snapshots/20270101-d2k",
        "DETACHED HASH    8f2c1a9 (restored via git update-ref --no-deref HEAD)",
        "LLM INVOCATION   NONE (Tier-0 deterministic handler)",
        "TIME TO PLAN     <2ms",
      ].join("\n"),
    },

    protected: {
      command: 'tsugi fix --yes "force push main"',
      latency: "6ms · GUARDRAIL",
      sourceNote: "Protected-branch policy in guardrail.rs blocks rewrite unless explicitly configured",
      lines: [
        { cls: "muted", text: "[probe.rs · 5ms]      branch=main (protected)  diverged=+1/-3" },
        { cls: "danger", text: "[guardrail.rs]        BLOCKED: force-push on protected branch 'main'" },
        { cls: "muted", text: "                      protected patterns: main, master, release/*" },
        { cls: "muted", text: "                      note: feature-branch --force auto-rewrites to --force-with-lease" },
        { cls: "gold",  text: "  policy override     requires allow_protected_branch_rewrite: true in config.json" },
        { cls: "ok",    text: "✓ Zero mutations executed. Remote history untouched." },
      ],
      undoLines: [
        { cls: "muted", text: "$ tsugi undo" },
        { cls: "ok",    text: "Nothing to roll back — guardrail halted execution before any mutation." },
      ],
      json: {
        root_cause: "Requested force-push targets protected branch 'main'",
        risk_tier: "HISTORY_REWRITE",
        execution_steps: [
          {
            cmd: "git status --short --branch",
            explanation: "Blocked unsafe push; suggest inspecting divergence or opening a PR from a feature branch",
            requires_confirmation: true,
          },
        ],
        rollback_cmd: "none (blocked pre-execution)",
      },
      vault: [
        "MUTATION STATUS  HALTED BEFORE SNAPSHOT",
        "PROTECTED REFS   main, master, release/*",
        "AUTO-CONFIRM     --yes refused on HISTORY_REWRITE without --force-dangerous",
        "SHELL SAFETY     non-git execution blocked in standard Git mode",
      ].join("\n"),
    },

    lockfile: {
      command: 'tsugi fix "resolve Cargo.lock merge conflict"',
      latency: "1.1ms + verify",
      sourceNote: "Canonical 11-lockfile registry in conflict_facts.rs + merge_resolver/",
      lines: [
        { cls: "muted", text: "[probe.rs · 6ms]      conflicts=1  path=Cargo.lock" },
        { cls: "gold",  text: "[conflict_facts.rs]   matched canonical lockfile (1 of 11 supported)" },
        { cls: "muted", text: "[merge_resolver]      deterministic regen — zero LLM tokens spent" },
        { cls: "gold",  text: "[safety_vault.rs]     snapshot_conflict_metadata saved (:1:, :2:, :3: stages)" },
        { cls: "cmd",   text: "  1/2  git checkout --ours -- Cargo.lock" },
        { cls: "cmd",   text: "  2/2  cargo generate-lockfile" },
        { cls: "ok",    text: "✓ Cargo.lock regenerated cleanly. Verify command passed." },
      ],
      undoLines: [
        { cls: "gold",  text: "$ tsugi undo" },
        { cls: "cmd",   text: "  restore unmerged index stages (:1: base, :2: ours, :3: theirs)" },
        { cls: "ok",    text: "✓ Exact pre-resolution conflict state restored." },
      ],
      json: {
        root_cause: "Merge conflict inside canonical lockfile Cargo.lock",
        risk_tier: "MUTATING_SAFE",
        execution_steps: [
          {
            cmd: "git checkout --ours -- Cargo.lock",
            explanation: "Clear conflict markers before deterministic lockfile regeneration",
            requires_confirmation: false,
          },
          {
            cmd: "cargo generate-lockfile",
            explanation: "Regenerate coherent dependency graph from Cargo.toml",
            requires_confirmation: false,
          },
        ],
        rollback_cmd: "tsugi undo",
      },
      vault: [
        "SNAPSHOT REF     refs/tsugi/snapshots/20270101-l11",
        "STAGE BLOBS      :1: ancestor, :2: ours, :3: theirs preserved",
        "REGISTRY COUNT   11 lockfiles (Cargo, npm, pnpm, yarn, bun, poetry, Pipfile, uv, go.sum, Gemfile)",
        "REPAIR LOOP      bounded 2..=4 iterations if verify fails",
      ].join("\n"),
    },

    recover: {
      command: "tsugi recover --limit 20",
      latency: "18ms · READ_ONLY",
      sourceNote: "Local reflog & fsck archaeology in recover.rs — no cloud backups needed",
      lines: [
        { cls: "muted", text: "[recover.rs · 18ms]   scanning reflog + dangling commit objects..." },
        { cls: "gold",  text: "  1. a91f0c2  2h ago   feat(auth): add token rotation   [reflog HEAD@{4}]" },
        { cls: "gold",  text: "  2. 4c8be11  6h ago   fix(ci): pin Windows test env    [dangling commit]" },
        { cls: "muted", text: "  3. 1f0d92a  1d ago   WIP: scratch experiment          [dangling commit]" },
        { cls: "ok",    text: "✓ Read-only scan complete. Use `git branch rescue <sha>` to recover." },
      ],
      undoLines: [
        { cls: "muted", text: "$ tsugi undo" },
        { cls: "ok",    text: "Nothing to roll back — `tsugi recover` is strictly READ_ONLY." },
      ],
      json: {
        root_cause: "User requested archaeology for reset or orphaned commits",
        risk_tier: "READ_ONLY",
        execution_steps: [
          {
            cmd: "git reflog -n 20",
            explanation: "Inspect recent local HEAD movements to locate unreachable commits",
            requires_confirmation: false,
          },
        ],
        rollback_cmd: "none (read-only)",
      },
      vault: [
        "MUTATION STATUS  NONE (READ_ONLY)",
        "DATA SOURCE      local .git/logs/HEAD + git fsck --unreachable",
        "NETWORK CALLS    0",
      ].join("\n"),
    },

    split: {
      command: "tsugi split --dry-run",
      latency: "~0.3s · GBNF SPLIT",
      sourceNote: "Uses tier0_split.rs + grammars/tsugi_split.gbnf",
      lines: [
        { cls: "muted", text: "[probe.rs · 6ms]      modified=5  untracked=1  scratch=1" },
        { cls: "gold",  text: "[split_inference]     grammar=tsugi_split.gbnf  clusters=2" },
        { cls: "cmd",   text: "  Cluster 1 · feat(parser): handle empty header edge case" },
        { cls: "muted", text: "    • src/parser.rs" },
        { cls: "muted", text: "    • tests/parser_edge.rs" },
        { cls: "cmd",   text: "  Cluster 2 · docs(readme): document Windows cmd one-liner" },
        { cls: "muted", text: "    • README.md" },
        { cls: "muted", text: "  Left unstaged (scratch): debug.log" },
        { cls: "ok",    text: "✓ Dry-run complete. Re-run `tsugi split` to commit progressively." },
      ],
      undoLines: [
        { cls: "muted", text: "$ tsugi undo" },
        { cls: "ok",    text: "Nothing to roll back — `--dry-run` makes zero modifications." },
      ],
      json: {
        root_cause: "Multiple unrelated working-tree edits ready to partition into atomic commits",
        risk_tier: "MUTATING_SAFE",
        execution_steps: [
          {
            cmd: "git add src/parser.rs tests/parser_edge.rs",
            explanation: "Stage parser fix and matching regression test together",
            requires_confirmation: false,
          },
          {
            cmd: "git add README.md",
            explanation: "Stage documentation update separately",
            requires_confirmation: false,
          },
        ],
        rollback_cmd: "git reset --mixed HEAD~2",
      },
      vault: [
        "GRAMMAR          grammars/tsugi_split.gbnf",
        "SCRATCH FILTER   *.log, *.tmp, .env.local left uncommitted",
        "COVERAGE GUARD   remainder reconciliation ensures zero dropped source files",
      ].join("\n"),
    },
  };

  /* ------------------------------------------------------------------------
     Helpers
     ------------------------------------------------------------------------ */
  let toastTimer = null;
  const toastEl = document.getElementById("toast");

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
      const label = btn.querySelector(".copy-label");
      const orig = label ? label.textContent : btn.textContent;
      btn.classList.add("is-copied");
      if (label) label.textContent = "COPIED";
      else btn.textContent = "COPIED";
      setTimeout(() => {
        btn.classList.remove("is-copied");
        if (label) label.textContent = orig;
        else btn.textContent = orig;
      }, 1500);
    }

    showToast("Copied to clipboard");
  }

  /* ------------------------------------------------------------------------
     Grid Overlay Toggle & Live HUD Coordinates
     ------------------------------------------------------------------------ */
  const gridToggle = document.getElementById("grid-toggle");
  const gridToggleState = document.getElementById("grid-toggle-state");
  const heroGridBtn = document.getElementById("hero-grid-btn");
  const coordsEl = document.getElementById("grid-coords");
  const bpEl = document.getElementById("grid-bp");

  function setGrid(on) {
    root.dataset.grid = on ? "on" : "off";
    if (gridToggle) gridToggle.setAttribute("aria-pressed", String(on));
    if (gridToggleState) gridToggleState.textContent = on ? "ON" : "OFF";
    if (heroGridBtn) {
      heroGridBtn.innerHTML = on
        ? 'Hide 12-col X-ray grid <kbd>G</kbd>'
        : 'Toggle 12-col X-ray grid <kbd>G</kbd>';
    }
  }

  function toggleGrid() {
    setGrid(root.dataset.grid !== "on");
  }

  gridToggle?.addEventListener("click", toggleGrid);
  heroGridBtn?.addEventListener("click", toggleGrid);

  function updateBreakpoint() {
    if (!bpEl) return;
    const w = window.innerWidth;
    bpEl.textContent = w <= 560 ? "MOBILE 4-COL" : w <= 780 ? "TABLET 6-COL" : "DESKTOP 12-COL";
  }
  updateBreakpoint();
  window.addEventListener("resize", updateBreakpoint, { passive: true });

  window.addEventListener(
    "pointermove",
    (e) => {
      if (root.dataset.grid !== "on" || !coordsEl) return;
      const x = String(Math.round(e.clientX)).padStart(4, "0");
      const y = String(Math.round(e.clientY)).padStart(4, "0");
      coordsEl.textContent = `X:${x} Y:${y}`;
    },
    { passive: true }
  );

  /* ------------------------------------------------------------------------
     Chaos / Guardrails Toggle + Kintsugi Repair Flash
     ------------------------------------------------------------------------ */
  const modeToggle = document.getElementById("mode-toggle");
  const modeToggleLabel = document.getElementById("mode-toggle-label");
  const heroStatusText = document.getElementById("hero-status-text");
  const repairFlash = document.getElementById("repair-flash");
  const btnRepair = document.getElementById("btn-repair");

  function triggerRepairFlash() {
    if (!repairFlash) return;
    repairFlash.classList.remove("is-playing");
    void repairFlash.offsetWidth;
    repairFlash.classList.add("is-playing");
  }

  function setMode(mode, withFlash = false) {
    const isChaos = mode === "chaos";
    root.dataset.mode = mode;
    if (modeToggle) modeToggle.setAttribute("aria-pressed", String(isChaos));
    if (modeToggleLabel) modeToggleLabel.textContent = isChaos ? "CHAOS" : "GUARDRAILS";
    if (heroStatusText) {
      heroStatusText.textContent = isChaos
        ? "CHAOS VIEW · UNGUARDED"
        : "APACHE-2.0 · NO CLOUD DEFAULT";
    }
    if (withFlash && !isChaos) {
      triggerRepairFlash();
      showToast("Kintsugi repair complete — guardrails restored");
    }
  }

  modeToggle?.addEventListener("click", () => {
    const next = root.dataset.mode === "chaos" ? "guardrails" : "chaos";
    setMode(next, true);
  });

  btnRepair?.addEventListener("click", () => {
    setMode("guardrails", true);
  });

  /* ------------------------------------------------------------------------
     Mobile Nav
     ------------------------------------------------------------------------ */
  const menuToggle = document.getElementById("menu-toggle");
  const mobileNav = document.getElementById("mobile-nav");

  menuToggle?.addEventListener("click", () => {
    const open = menuToggle.getAttribute("aria-expanded") === "true";
    menuToggle.setAttribute("aria-expanded", String(!open));
    if (mobileNav) mobileNav.hidden = open;
  });

  mobileNav?.querySelectorAll("a").forEach((a) => {
    a.addEventListener("click", () => {
      menuToggle?.setAttribute("aria-expanded", "false");
      mobileNav.hidden = true;
    });
  });

  /* ------------------------------------------------------------------------
     Scroll Progress Bar
     ------------------------------------------------------------------------ */
  const progressBar = document.getElementById("scroll-progress-bar");
  function updateScrollProgress() {
    if (!progressBar) return;
    const max = document.documentElement.scrollHeight - window.innerHeight;
    const pct = max > 0 ? Math.min(100, Math.max(0, (window.scrollY / max) * 100)) : 0;
    progressBar.style.width = `${pct.toFixed(2)}%`;
  }
  window.addEventListener("scroll", updateScrollProgress, { passive: true });
  updateScrollProgress();

  /* ------------------------------------------------------------------------
     Install Tabs (Hero + CTA synced independently)
     ------------------------------------------------------------------------ */
  document.querySelectorAll(".install-tab").forEach((tab) => {
    tab.addEventListener("click", () => {
      const target = tab.dataset.installTarget;
      const key = tab.dataset.installKey;
      const cmd = INSTALL_CMDS[key];
      if (!target || !cmd) return;

      document.querySelectorAll(`.install-tab[data-install-target="${target}"]`).forEach((t) => {
        const active = t === tab;
        t.classList.toggle("is-active", active);
        t.setAttribute("aria-selected", String(active));
      });

      const codeEl = document.getElementById(`${target}-install-cmd`);
      if (codeEl) codeEl.textContent = cmd;
    });
  });

  document.querySelectorAll("[data-copy-from]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const src = document.getElementById(btn.dataset.copyFrom);
      if (src) copyText(src.textContent.trim(), btn);
    });
  });

  /* ------------------------------------------------------------------------
     Interactive Recovery Simulator
     ------------------------------------------------------------------------ */
  const simCmdLine = document.getElementById("sim-command-line");
  const simLatency = document.getElementById("sim-latency-badge");
  const simTermOut = document.getElementById("sim-terminal-output");
  const simJsonOut = document.getElementById("sim-json-output");
  const simVaultOut = document.getElementById("sim-vault-output");
  const simSourceNote = document.getElementById("sim-source-note");
  const simStatePill = document.getElementById("sim-state-pill");

  let activeScenario = "rebase";
  let streamTimers = [];

  function clearStreamTimers() {
    streamTimers.forEach((id) => clearTimeout(id));
    streamTimers = [];
  }

  function appendLine(container, item) {
    const span = document.createElement("span");
    span.className = `sim-line sim-line--${item.cls || "ink"}`;
    span.textContent = item.text;
    container.appendChild(span);
  }

  function renderScenario(key, stream = true) {
    const data = SCENARIOS[key];
    if (!data || !simTermOut || !simJsonOut || !simVaultOut) return;

    activeScenario = key;
    clearStreamTimers();

    if (simCmdLine) simCmdLine.textContent = data.command;
    if (simLatency) simLatency.textContent = data.latency;
    if (simSourceNote) simSourceNote.textContent = data.sourceNote;
    if (simStatePill) simStatePill.textContent = "SNAPSHOT READY";

    simJsonOut.textContent = JSON.stringify(data.json, null, 2);
    simVaultOut.textContent = data.vault;
    simTermOut.textContent = "";

    const reduced = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    if (!stream || reduced) {
      data.lines.forEach((line) => appendLine(simTermOut, line));
      return;
    }

    data.lines.forEach((line, idx) => {
      const id = setTimeout(() => appendLine(simTermOut, line), idx * 105);
      streamTimers.push(id);
    });
  }

  document.querySelectorAll(".sim-scenario").forEach((btn) => {
    btn.addEventListener("click", () => {
      document.querySelectorAll(".sim-scenario").forEach((b) => {
        const active = b === btn;
        b.classList.toggle("is-active", active);
        b.setAttribute("aria-selected", String(active));
      });
      renderScenario(btn.dataset.scenario, true);
    });
  });

  document.querySelectorAll(".xray-tab").forEach((tab) => {
    tab.addEventListener("click", () => {
      const target = tab.dataset.xray;
      document.querySelectorAll(".xray-tab").forEach((t) => {
        const active = t === tab;
        t.classList.toggle("is-active", active);
        t.setAttribute("aria-selected", String(active));
      });
      ["terminal", "json", "vault"].forEach((name) => {
        const pane = document.getElementById(`sim-pane-${name}`);
        if (!pane) return;
        const show = name === target;
        pane.hidden = !show;
        pane.classList.toggle("is-active", show);
      });
    });
  });

  document.getElementById("sim-replay-btn")?.addEventListener("click", () => {
    renderScenario(activeScenario, true);
  });

  document.getElementById("sim-undo-btn")?.addEventListener("click", () => {
    const data = SCENARIOS[activeScenario];
    if (!data || !simTermOut) return;
    clearStreamTimers();
    // Switch to terminal tab so rollback replay is visible
    document.querySelector('.xray-tab[data-xray="terminal"]')?.click();
    simTermOut.textContent = "";
    if (simStatePill) simStatePill.textContent = "ROLLING BACK...";
    data.undoLines.forEach((line, idx) => {
      const id = setTimeout(() => {
        appendLine(simTermOut, line);
        if (idx === data.undoLines.length - 1 && simStatePill) {
          simStatePill.textContent = "ROLLED BACK";
        }
      }, idx * 95);
      streamTimers.push(id);
    });
  });

  renderScenario("rebase", false);

  /* ------------------------------------------------------------------------
     Architecture Layer Focus Rail
     ------------------------------------------------------------------------ */
  const archGold = document.getElementById("arch-flow-gold");
  const archCards = document.querySelectorAll(".arch-card");

  function focusLayer(card) {
    const idx = Math.max(0, Math.min(3, Number(card.dataset.layer || 1) - 1));
    archCards.forEach((c) => c.classList.toggle("is-focused", c === card));
    if (archGold) archGold.style.transform = `translateX(${idx * 100}%)`;
  }

  archCards.forEach((card) => {
    card.addEventListener("mouseenter", () => focusLayer(card));
    card.addEventListener("focus", () => focusLayer(card));
    card.addEventListener("click", () => focusLayer(card));
  });

  /* ------------------------------------------------------------------------
     Risk Tier Interactive Policy Readout
     ------------------------------------------------------------------------ */
  const TIER_POLICIES = {
    READ_ONLY:
      "READ_ONLY: status, reflog, rev-list, cherry, describe, shortlog, count-objects. Auto-allowed in bounded INSPECT loops with zero disk mutations.",
    MUTATING_SAFE:
      "MUTATING_SAFE: stash, switch, fetch, restore --staged. Pinned in SafetyVault first; eligible for `--yes` auto-confirmation.",
    MUTATING_DANGEROUS:
      "MUTATING_DANGEROUS: clean, hard reset, single-file restore. Always prompts unless both `--yes --force-dangerous` are passed explicitly.",
    HISTORY_REWRITE:
      "HISTORY_REWRITE: rebase, amend, reset --soft, force-push. Hard-blocks main, master, release/* and rewrites feature `--force` to `--force-with-lease`.",
  };

  const tierReadoutText = document.getElementById("tier-readout-text");
  document.querySelectorAll(".tier-card").forEach((card) => {
    const activate = () => {
      const msg = TIER_POLICIES[card.dataset.tier];
      if (msg && tierReadoutText) tierReadoutText.textContent = msg;
    };
    card.addEventListener("mouseenter", activate);
    card.addEventListener("click", activate);
    card.addEventListener("focus", activate);
  });

  /* ------------------------------------------------------------------------
     Command Matrix Filter & Click-to-Copy
     ------------------------------------------------------------------------ */
  document.querySelectorAll(".filter-chip").forEach((chip) => {
    chip.addEventListener("click", () => {
      const filter = chip.dataset.cmdFilter;
      document.querySelectorAll(".filter-chip").forEach((c) => {
        const active = c === chip;
        c.classList.toggle("is-active", active);
        c.setAttribute("aria-selected", String(active));
      });
      document.querySelectorAll(".cmd-card").forEach((card) => {
        card.hidden = filter !== "all" && card.dataset.cat !== filter;
      });
    });
  });

  document.querySelectorAll(".cmd-card").forEach((card) => {
    card.addEventListener("click", () => {
      const cmd = card.dataset.copy;
      if (cmd) copyText(cmd);
    });
  });

  /* ------------------------------------------------------------------------
     Scroll Reveal & Benchmark Counter Animation
     ------------------------------------------------------------------------ */
  const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  const revealEls = document.querySelectorAll("[data-reveal]");

  if (reducedMotion || !("IntersectionObserver" in window)) {
    revealEls.forEach((el) => el.classList.add("is-visible"));
  } else {
    const io = new IntersectionObserver(
      (entries) => {
        entries.forEach((entry) => {
          if (entry.isIntersecting) {
            entry.target.classList.add("is-visible");
            io.unobserve(entry.target);
          }
        });
      },
      { threshold: 0.12 }
    );
    revealEls.forEach((el) => io.observe(el));
  }

  const counterEls = document.querySelectorAll("[data-count-to]");
  if (!reducedMotion && "IntersectionObserver" in window) {
    const cio = new IntersectionObserver(
      (entries) => {
        entries.forEach((entry) => {
          if (!entry.isIntersecting) return;
          const el = entry.target;
          const target = parseFloat(el.dataset.countTo || "0");
          const suffix = el.dataset.suffix || "";
          const start = performance.now();
          const duration = 700;
          function tick(now) {
            const t = Math.min(1, (now - start) / duration);
            const eased = 1 - Math.pow(1 - t, 3);
            el.textContent = `${(target * eased).toFixed(1)}${suffix}`;
            if (t < 1) requestAnimationFrame(tick);
          }
          requestAnimationFrame(tick);
          cio.unobserve(el);
        });
      },
      { threshold: 0.35 }
    );
    counterEls.forEach((el) => cio.observe(el));
  }

  /* ------------------------------------------------------------------------
     Keyboard Shortcuts (G = Grid, C = Chaos, R = Repair, Esc = Reset)
     ------------------------------------------------------------------------ */
  document.addEventListener("keydown", (e) => {
    if (e.metaKey || e.ctrlKey || e.altKey) return;
    const tag = (e.target && e.target.tagName) || "";
    if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return;

    const k = e.key.toLowerCase();
    if (k === "g") {
      toggleGrid();
    } else if (k === "c") {
      const next = root.dataset.mode === "chaos" ? "guardrails" : "chaos";
      setMode(next, true);
    } else if (k === "r") {
      setMode("guardrails", true);
    } else if (k === "escape") {
      setGrid(false);
    }
  });
})();
