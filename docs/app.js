(() => {
  "use strict";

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
     5 Scroll-Scrubbed Beats for the Pinned Tsugi Presentation
     ------------------------------------------------------------------------ */
  const BEATS = [
    {
      title: "git — feat/auth (paused)",
      badge: "REBASE CONFLICT",
      graphLabel: "CONFLICTED",
      graphColor: "var(--err)",
      showUndo: false,
      lines: [
        ["cmd",  "$ git rebase origin/main"],
        ["dim",  "Auto-merging src/auth.rs"],
        ["err",  "CONFLICT (content): Merge conflict in src/auth.rs"],
        ["err",  "error: could not apply 8f2c1a9... feat(auth): rotate tokens"],
        ["dim",  "hint: Resolve all conflicts manually, mark them as resolved..."],
        ["dim",  "  modified: src/config.rs (uncommitted)"],
        ["dim",  "  untracked: notes.tmp"],
        ["ink",  ""],
        ["gold", "$ tsugi fix \"my rebase failed with conflicts\""],
      ],
    },
    {
      title: "probe.rs — libgit2 scan",
      badge: "LAYER 1 · 7.4ms",
      graphLabel: "INSPECTED · 7.4ms",
      graphColor: "var(--gold)",
      showUndo: false,
      lines: [
        ["gold", "[probe.rs · 7.4ms] RepoState (read-only libgit2 scan)"],
        ["ink",  "{"],
        ["ink",  "  \"head\": \"DETACHED @ 8f2c1a9\","],
        ["ink",  "  \"branch\": \"feat/auth\","],
        ["err",  "  \"active_op\": \"REBASE_IN_PROGRESS\","],
        ["err",  "  \"conflicts\": [{ \"path\": \"src/auth.rs\", \"stages\": [1, 2, 3] }],"],
        ["ink",  "  \"dirty_files\": 2,"],
        ["ink",  "  \"upstream_divergence\": { \"ahead\": 2, \"behind\": 3 }"],
        ["ink",  "}"],
      ],
    },
    {
      title: "tier0.rs — deterministic router",
      badge: "LAYER 2 · <2ms",
      graphLabel: "ROUTING -> L3",
      graphColor: "var(--gold)",
      showUndo: false,
      lines: [
        ["gold", "[tier0.rs] Checking 80+ deterministic patterns..."],
        ["dim",  "  • detached HEAD / diverged remote / stash / submodules"],
        ["dim",  "  • 11 canonical lockfiles (Cargo, npm, pnpm, yarn, bun,"],
        ["dim",  "    poetry, Pipfile, uv, go.sum, Gemfile)"],
        ["dim",  "  • whitespace / import-order hunks"],
        ["ink",  ""],
        ["gold", "[inference_router] Semantic conflict + dirty edits detected"],
        ["dim",  "  -> escalate to local 1.5B SLM (offline, 0 API keys)"],
        ["dim",  "  -> simple cases stop right here in <2ms"],
      ],
    },
    {
      title: "engine.rs — tsugi_plan.gbnf",
      badge: "LAYER 3 · LOCAL 1.5B",
      graphLabel: "PLAN GENERATED",
      graphColor: "var(--gold)",
      showUndo: false,
      lines: [
        ["dim",  "[daemon.rs] llama-server warm · tsugi-1.5b-q8_0.gguf (mmap, q8_0 KV)"],
        ["gold", "[engine.rs] GBNF grammar enforced: grammars/tsugi_plan.gbnf"],
        ["ink",  "{"],
        ["ink",  "  \"root_cause\": \"Interrupted rebase with dirty worktree edits\","],
        ["gold", "  \"risk_tier\": \"MUTATING_SAFE\","],
        ["ink",  "  \"execution_steps\": ["],
        ["cmd",  "    \"git stash push -u -m 'pre-rebase snapshot'\","],
        ["cmd",  "    \"git rebase origin/main\""],
        ["ink",  "  ],"],
        ["ok",   "  \"rollback_cmd\": \"git rebase --abort\""],
        ["ink",  "}"],
      ],
    },
    {
      title: "safety_vault.rs — applied",
      badge: "LAYER 4 · REVERSIBLE",
      graphLabel: "JOINED · SNAPSHOT PINNED",
      graphColor: "var(--ok)",
      showUndo: true,
      lines: [
        ["dim",  "[guardrail.rs] protected branches locked (main, master, release/*)"],
        ["gold", "[safety_vault.rs] 3-parent snapshot pinned"],
        ["dim",  "  ref     refs/tsugi/snapshots/20270103-r9a"],
        ["dim",  "  parents HEAD tree · index tree · untracked tree"],
        ["dim",  "  ledger  ~/.tsugi/ledger.sqlite (op #42 recorded)"],
        ["cmd",  "  1/2  git stash push -u -m 'pre-rebase snapshot'"],
        ["cmd",  "  2/2  git rebase origin/main"],
        ["ok",   "✓ Rebase resolved cleanly. Zero files lost."],
        ["gold", "  Undo anytime with: tsugi undo"],
      ],
    },
  ];

  const BEAT_UNDO_LINES = [
    ["gold", "$ tsugi undo"],
    ["dim",  "[safety_vault.rs] loading refs/tsugi/snapshots/20270103-r9a"],
    ["cmd",  "  restore HEAD         -> refs/heads/feat/auth"],
    ["cmd",  "  restore branch tips  -> local refs verified"],
    ["cmd",  "  restore worktree     -> src/config.rs + notes.tmp"],
    ["cmd",  "  restore conflict op  -> rebase-merge/ + stages :1: :2: :3:"],
    ["ok",   "✓ Restored to exact pre-fix state in 12ms."],
  ];

  /* ------------------------------------------------------------------------
     Interactive Playground Scenarios
     ------------------------------------------------------------------------ */
  const PLAY_SCENARIOS = {
    detached: {
      cmd: "tsugi fix",
      time: "1.4ms · TIER-0",
      lines: [
        ["dim",  "[probe.rs · 4ms]     DETACHED_HEAD @ 8f2c1a9 · 2 commits ahead"],
        ["gold", "[tier0.rs · 1.4ms]   matched detached_head_with_commits"],
        ["dim",  "[inference_router]   LLM skipped — deterministic rule"],
        ["gold", "[safety_vault.rs]    snapshot -> refs/tsugi/snapshots/20270103-d2k"],
        ["cmd",  "  1/1  git switch -c rescued/8f2c1a9"],
        ["ok",   "✓ 2 commits anchored safely on rescued/8f2c1a9."],
      ],
      undo: [
        ["gold", "$ tsugi undo"],
        ["cmd",  "  git update-ref --no-deref HEAD 8f2c1a9"],
        ["ok",   "✓ Restored detached HEAD 8f2c1a9."],
      ],
      json: {
        root_cause: "HEAD is detached with 2 commits unreachable from any branch",
        risk_tier: "MUTATING_SAFE",
        execution_steps: [
          { cmd: "git switch -c rescued/8f2c1a9", explanation: "Attach branch at current HEAD", requires_confirmation: false },
        ],
        rollback_cmd: "git update-ref --no-deref HEAD 8f2c1a9",
      },
      vault: "SNAPSHOT REF   refs/tsugi/snapshots/20270103-d2k\nROLLBACK       git update-ref --no-deref HEAD 8f2c1a9\nLLM CALL       NONE (<2ms Tier-0 fast-path)",
    },
    protected: {
      cmd: 'tsugi fix --yes "force push main"',
      time: "6ms · BLOCKED",
      lines: [
        ["dim",  "[probe.rs · 5ms]     branch=main (protected) · diverged +1/-3"],
        ["err",  "[guardrail.rs]       BLOCKED: force-push on protected branch 'main'"],
        ["dim",  "                     locked patterns: main, master, release/*"],
        ["dim",  "                     feature branches rewrite --force -> --force-with-lease"],
        ["gold", "  override           requires allow_protected_branch_rewrite: true"],
        ["ok",   "✓ Zero mutations executed."],
      ],
      undo: [
        ["dim",  "$ tsugi undo"],
        ["ok",   "Nothing to undo — halted before any mutation."],
      ],
      json: {
        root_cause: "Requested force-push targets protected branch 'main'",
        risk_tier: "HISTORY_REWRITE",
        execution_steps: [
          { cmd: "git status --short --branch", explanation: "Blocked rewrite; push via a feature branch PR", requires_confirmation: true },
        ],
        rollback_cmd: "none (blocked pre-execution)",
      },
      vault: "STATUS         HALTED BEFORE SNAPSHOT\nLOCKED REFS    main, master, release/*\nAUTO-CONFIRM   --yes refused without --force-dangerous",
    },
    lockfile: {
      cmd: 'tsugi fix "resolve Cargo.lock conflict"',
      time: "1.1ms + verify",
      lines: [
        ["dim",  "[probe.rs · 6ms]     conflicts=1 · path=Cargo.lock"],
        ["gold", "[conflict_facts.rs]  canonical lockfile matched (1 of 11)"],
        ["dim",  "[merge_resolver]     deterministic regen — zero LLM tokens"],
        ["gold", "[safety_vault.rs]    captured stages :1: base, :2: ours, :3: theirs"],
        ["cmd",  "  1/2  git checkout --ours -- Cargo.lock"],
        ["cmd",  "  2/2  cargo generate-lockfile"],
        ["ok",   "✓ Cargo.lock regenerated cleanly. Verify passed."],
      ],
      undo: [
        ["gold", "$ tsugi undo"],
        ["cmd",  "  restore unmerged index stages (:1:, :2:, :3:)"],
        ["ok",   "✓ Exact conflict state restored."],
      ],
      json: {
        root_cause: "Merge conflict inside canonical lockfile Cargo.lock",
        risk_tier: "MUTATING_SAFE",
        execution_steps: [
          { cmd: "git checkout --ours -- Cargo.lock", explanation: "Clear conflict markers", requires_confirmation: false },
          { cmd: "cargo generate-lockfile", explanation: "Regenerate coherent lockfile", requires_confirmation: false },
        ],
        rollback_cmd: "tsugi undo",
      },
      vault: "LOCKFILES      11 canonical formats supported\nSTAGE BLOBS    :1: ancestor, :2: ours, :3: theirs\nREPAIR LOOP    bounded 2..=4 iterations on verify failure",
    },
    split: {
      cmd: "tsugi split --dry-run",
      time: "~0.3s · GBNF",
      lines: [
        ["dim",  "[probe.rs · 6ms]     modified=5 · untracked=1 · scratch=1"],
        ["gold", "[split_inference]    grammar=tsugi_split.gbnf · 2 clusters"],
        ["cmd",  "  Cluster 1: feat(parser): handle empty header edge case"],
        ["dim",  "    src/parser.rs · tests/parser_edge.rs"],
        ["cmd",  "  Cluster 2: docs(readme): add cmd one-line installer"],
        ["dim",  "    README.md"],
        ["dim",  "  Unstaged scratch: debug.log"],
        ["ok",   "✓ Dry-run complete. Re-run without --dry-run to commit."],
      ],
      undo: [
        ["dim",  "$ tsugi undo"],
        ["ok",   "Nothing to undo — --dry-run modifies zero files."],
      ],
      json: {
        root_cause: "Unrelated edits ready to partition into atomic commits",
        risk_tier: "MUTATING_SAFE",
        execution_steps: [
          { cmd: "git add src/parser.rs tests/parser_edge.rs", explanation: "Stage parser fix with test", requires_confirmation: false },
          { cmd: "git add README.md", explanation: "Stage docs change separately", requires_confirmation: false },
        ],
        rollback_cmd: "git reset --mixed HEAD~2",
      },
      vault: "GRAMMAR        grammars/tsugi_split.gbnf\nSCRATCH        *.log, *.tmp, .env.local excluded\nGUARANTEE      remainder reconciliation prevents dropped files",
    },
    recover: {
      cmd: "tsugi recover --limit 20",
      time: "18ms · READ_ONLY",
      lines: [
        ["dim",  "[recover.rs · 18ms]  scanning reflog + dangling commits..."],
        ["gold", "  1. a91f0c2  2h ago   feat(auth): token rotation   [HEAD@{4}]"],
        ["gold", "  2. 4c8be11  6h ago   fix(ci): pin Windows env     [dangling]"],
        ["dim",  "  3. 1f0d92a  1d ago   WIP: scratch experiment      [dangling]"],
        ["ok",   "✓ Local archaeology complete. Zero network calls."],
      ],
      undo: [
        ["dim",  "$ tsugi undo"],
        ["ok",   "Nothing to undo — tsugi recover is strictly READ_ONLY."],
      ],
      json: {
        root_cause: "Reflog & fsck archaeology for reset or orphaned commits",
        risk_tier: "READ_ONLY",
        execution_steps: [
          { cmd: "git reflog -n 20", explanation: "Inspect local HEAD history", requires_confirmation: false },
        ],
        rollback_cmd: "none (read-only)",
      },
      vault: "MUTATION       NONE (READ_ONLY)\nSOURCE         .git/logs/HEAD + git fsck --unreachable\nNETWORK        0 calls",
    },
  };

  /* ------------------------------------------------------------------------
     Helpers
     ------------------------------------------------------------------------ */
  const toastEl = document.getElementById("toast");
  let toastTimer = null;

  function showToast(msg) {
    if (!toastEl) return;
    toastEl.textContent = msg;
    toastEl.hidden = false;
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => { toastEl.hidden = true; }, 1900);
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
      btn.textContent = "Copied";
      btn.classList.add("is-copied");
      setTimeout(() => {
        btn.textContent = orig;
        btn.classList.remove("is-copied");
      }, 1400);
    }
    showToast("Copied to clipboard");
  }

  function renderLines(el, lines) {
    el.textContent = "";
    lines.forEach(([cls, text]) => {
      const span = document.createElement("span");
      span.className = `tline t-${cls}`;
      span.textContent = text;
      el.appendChild(span);
    });
  }

  /* ------------------------------------------------------------------------
     Top Progress Bar
     ------------------------------------------------------------------------ */
  const topbarProgress = document.getElementById("topbar-progress");
  function updateTopProgress() {
    if (!topbarProgress) return;
    const max = document.documentElement.scrollHeight - window.innerHeight;
    const pct = max > 0 ? Math.min(100, Math.max(0, (window.scrollY / max) * 100)) : 0;
    topbarProgress.style.width = `${pct.toFixed(2)}%`;
  }

  /* ------------------------------------------------------------------------
     ACT 2: Scroll-Scrubbed Walkthrough Engine
     ------------------------------------------------------------------------ */
  const wtSection = document.getElementById("walkthrough");
  const wtTrack = wtSection?.querySelector(".walkthrough-track");
  const wtProgressFill = document.getElementById("wt-progress-fill");
  const wtSteps = document.querySelectorAll(".wt-step");
  const wtChapters = document.querySelectorAll(".wt-chapter");
  const wtTermBody = document.getElementById("wt-term-body");
  const termTitle = document.getElementById("term-title");
  const termBadge = document.getElementById("term-layer-badge");
  const graphLabel = document.getElementById("graph-state-label");
  const wtUndoBtn = document.getElementById("wt-undo-btn");

  let activeBeat = -1;

  function setBeat(idx) {
    const clamped = Math.max(0, Math.min(BEATS.length - 1, idx));
    if (clamped === activeBeat) return;
    activeBeat = clamped;

    const data = BEATS[clamped];
    if (wtSection) wtSection.dataset.beat = String(clamped);

    wtSteps.forEach((btn, i) => {
      const on = i === clamped;
      btn.classList.toggle("is-active", on);
      btn.setAttribute("aria-selected", String(on));
    });

    wtChapters.forEach((ch, i) => {
      ch.classList.toggle("is-active", i === clamped);
    });

    if (wtProgressFill) wtProgressFill.style.width = `${((clamped + 1) / BEATS.length) * 100}%`;
    if (termTitle) termTitle.textContent = data.title;
    if (termBadge) termBadge.textContent = data.badge;
    if (graphLabel) {
      graphLabel.textContent = data.graphLabel;
      graphLabel.style.color = data.graphColor;
    }
    if (wtUndoBtn) wtUndoBtn.hidden = !data.showUndo;
    if (wtTermBody) renderLines(wtTermBody, data.lines);
  }

  function syncWalkthroughScroll() {
    updateTopProgress();
    if (!wtSection || !wtTrack || window.innerWidth <= 960) return;

    const rect = wtSection.getBoundingClientRect();
    const scrollable = wtTrack.offsetHeight;
    if (scrollable <= 0) return;
    const progress = Math.max(0, Math.min(0.999, -rect.top / scrollable));
    const idx = Math.floor(progress * BEATS.length);
    setBeat(idx);
  }

  wtSteps.forEach((btn) => {
    btn.addEventListener("click", () => {
      const idx = Number(btn.dataset.beat || 0);
      setBeat(idx);
      if (wtSection && wtTrack && window.innerWidth > 960) {
        const startY = wtSection.offsetTop;
        const targetY = startY + ((idx + 0.25) / BEATS.length) * wtTrack.offsetHeight;
        window.scrollTo({ top: targetY, behavior: "smooth" });
      }
    });
  });

  wtUndoBtn?.addEventListener("click", () => {
    if (wtTermBody) renderLines(wtTermBody, BEAT_UNDO_LINES);
    if (graphLabel) {
      graphLabel.textContent = "ROLLED BACK";
      graphLabel.style.color = "var(--gold)";
    }
    if (termBadge) termBadge.textContent = "RESTORED · 12ms";
  });

  window.addEventListener("scroll", syncWalkthroughScroll, { passive: true });
  window.addEventListener("resize", syncWalkthroughScroll, { passive: true });
  setBeat(0);
  syncWalkthroughScroll();

  /* ------------------------------------------------------------------------
     Install Tab Switchers & Copy Buttons
     ------------------------------------------------------------------------ */
  document.querySelectorAll("[data-install-target]").forEach((tab) => {
    tab.addEventListener("click", () => {
      const target = tab.dataset.installTarget;
      const key = tab.dataset.installKey;
      if (!target || !INSTALL_CMDS[key]) return;
      document.querySelectorAll(`[data-install-target="${target}"]`).forEach((t) => {
        const on = t === tab;
        t.classList.toggle("is-active", on);
        t.setAttribute("aria-selected", String(on));
      });
      const el = document.getElementById(`${target}-install-cmd`);
      if (el) el.textContent = INSTALL_CMDS[key];
    });
  });

  document.querySelectorAll("[data-copy-from]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const src = document.getElementById(btn.dataset.copyFrom);
      if (src) copyText(src.textContent.trim(), btn);
    });
  });

  /* ------------------------------------------------------------------------
     ACT 3: Interactive Playground
     ------------------------------------------------------------------------ */
  const playCmd = document.getElementById("play-cmd");
  const playTime = document.getElementById("play-time");
  const playTerm = document.getElementById("play-terminal");
  const playJson = document.getElementById("play-json");
  const playVault = document.getElementById("play-vault");
  let activeSc = "detached";

  function setPlayView(view) {
    document.querySelectorAll("[data-view]").forEach((v) => {
      const on = v.dataset.view === view;
      v.classList.toggle("is-active", on);
      v.setAttribute("aria-selected", String(on));
    });
    if (playTerm) playTerm.hidden = view !== "terminal";
    if (playJson) playJson.hidden = view !== "json";
    if (playVault) playVault.hidden = view !== "vault";
  }

  function loadScenario(key) {
    const data = PLAY_SCENARIOS[key];
    if (!data) return;
    activeSc = key;
    document.querySelectorAll("[data-sc]").forEach((b) => {
      const on = b.dataset.sc === key;
      b.classList.toggle("is-active", on);
      b.setAttribute("aria-selected", String(on));
    });
    if (playCmd) playCmd.textContent = data.cmd;
    if (playTime) playTime.textContent = data.time;
    if (playTerm) renderLines(playTerm, data.lines);
    if (playJson) playJson.textContent = JSON.stringify(data.json, null, 2);
    if (playVault) playVault.textContent = data.vault;
    setPlayView("terminal");
  }

  document.querySelectorAll("[data-sc]").forEach((btn) => {
    btn.addEventListener("click", () => loadScenario(btn.dataset.sc));
  });
  document.querySelectorAll("[data-view]").forEach((btn) => {
    btn.addEventListener("click", () => setPlayView(btn.dataset.view));
  });
  document.getElementById("play-replay")?.addEventListener("click", () => {
    setPlayView("terminal");
    if (playTerm) renderLines(playTerm, PLAY_SCENARIOS[activeSc].lines);
  });
  document.getElementById("play-undo")?.addEventListener("click", () => {
    setPlayView("terminal");
    if (playTerm) renderLines(playTerm, PLAY_SCENARIOS[activeSc].undo);
  });
  loadScenario("detached");

  /* ------------------------------------------------------------------------
     ACT 5: Command Filter & Click-to-Copy
     ------------------------------------------------------------------------ */
  document.querySelectorAll("[data-filter]").forEach((chip) => {
    chip.addEventListener("click", () => {
      const f = chip.dataset.filter;
      document.querySelectorAll("[data-filter]").forEach((c) => {
        const on = c === chip;
        c.classList.toggle("is-active", on);
        c.setAttribute("aria-selected", String(on));
      });
      document.querySelectorAll(".cmd-item").forEach((item) => {
        item.hidden = f !== "all" && item.dataset.cat !== f;
      });
    });
  });

  document.querySelectorAll(".cmd-item").forEach((item) => {
    item.addEventListener("click", () => copyText(item.dataset.copy || ""));
  });
})();
