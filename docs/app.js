(() => {
  "use strict";

  const INSTALL_CMDS = {
    ps: "irm https://raw.githubusercontent.com/hassanibnasad/tsugi/main/install.ps1 | iex",
    sh: "curl -fsSL https://raw.githubusercontent.com/hassanibnasad/tsugi/main/install.sh | sh",
    cmd: 'powershell -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/hassanibnasad/tsugi/main/install.ps1 | iex"',
    scoop: "scoop bucket add tsugi https://github.com/hassanibnasad/tsugi\nscoop install tsugi",
    cargo: "git clone https://github.com/hassanibnasad/tsugi.git\ncd tsugi\ncargo build --release",
  };

  const LAB_SCENARIOS = {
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
        execution_steps: [{ cmd: "git switch -c rescued/8f2c1a9", explanation: "Attach branch at HEAD", requires_confirmation: false }],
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
        ["dim", "$ tsugi undo"],
        ["ok",  "Nothing to undo — halted before any mutation."],
      ],
      json: {
        root_cause: "Requested force-push targets protected branch 'main'",
        risk_tier: "HISTORY_REWRITE",
        execution_steps: [{ cmd: "git status --short --branch", explanation: "Blocked unsafe push", requires_confirmation: true }],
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
          { cmd: "git checkout --ours -- Cargo.lock", explanation: "Clear markers", requires_confirmation: false },
          { cmd: "cargo generate-lockfile", explanation: "Regenerate coherent graph", requires_confirmation: false },
        ],
        rollback_cmd: "tsugi undo",
      },
      vault: "LOCKFILES      11 canonical formats supported\nSTAGE BLOBS    :1: ancestor, :2: ours, :3: theirs\nREPAIR LOOP    bounded 2..=4 iterations on verify failure",
    },
    rebase: {
      cmd: 'tsugi fix "my rebase failed with conflicts"',
      time: "~0.4s · LOCAL SLM",
      lines: [
        ["dim",  "[probe.rs · 7ms]     state=REBASE_IN_PROGRESS · conflicts=1 · dirty=2"],
        ["dim",  "[daemon.rs]          llama-server warm (tsugi-1.5b-q8_0.gguf, mmap)"],
        ["gold", "[engine.rs]          grammar=tsugi_plan.gbnf · risk_tier=MUTATING_SAFE"],
        ["gold", "[safety_vault.rs]    3-parent snapshot -> refs/tsugi/snapshots/20270103-r9a"],
        ["cmd",  "  1/2  git stash push -u -m 'pre-rebase snapshot'"],
        ["cmd",  "  2/2  git rebase origin/main"],
        ["ok",   "✓ Rebase resolved cleanly. Zero files lost."],
      ],
      undo: [
        ["gold", "$ tsugi undo"],
        ["cmd",  "  restore HEAD, branch tips, dirty worktree & conflict metadata"],
        ["ok",   "✓ Pre-fix state restored in 12ms."],
      ],
      json: {
        root_cause: "Interrupted rebase with uncommitted working tree edits",
        risk_tier: "MUTATING_SAFE",
        execution_steps: [
          { cmd: "git stash push -u -m 'pre-rebase snapshot'", explanation: "Protect dirty edits", requires_confirmation: false },
          { cmd: "git rebase origin/main", explanation: "Replay commits cleanly", requires_confirmation: false },
        ],
        rollback_cmd: "git rebase --abort",
      },
      vault: "SNAPSHOT REF   refs/tsugi/snapshots/20270103-r9a\nPARENTS        3 (HEAD, index tree, untracked tree)\nLEDGER         ~/.tsugi/ledger.sqlite",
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
        ["ok",   "✓ Scratch debug.log left unstaged."],
      ],
      undo: [
        ["dim", "$ tsugi undo"],
        ["ok",  "Nothing to undo — --dry-run modifies zero files."],
      ],
      json: {
        root_cause: "Unrelated edits ready to split into atomic commits",
        risk_tier: "MUTATING_SAFE",
        execution_steps: [
          { cmd: "git add src/parser.rs tests/parser_edge.rs", explanation: "Stage parser fix + test", requires_confirmation: false },
          { cmd: "git add README.md", explanation: "Stage docs separately", requires_confirmation: false },
        ],
        rollback_cmd: "git reset --mixed HEAD~2",
      },
      vault: "GRAMMAR        grammars/tsugi_split.gbnf\nSCRATCH        *.log, *.tmp, .env.local excluded",
    },
  };

  /* Helpers */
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
      const s = document.createElement("span");
      s.className = `tline c-${cls}`;
      s.textContent = text;
      el.appendChild(s);
    });
  }

  /* Index Drawer */
  const drawer = document.getElementById("index-drawer");
  const openBtn = document.getElementById("index-open");
  const closeBtn = document.getElementById("index-close");
  const scrim = document.getElementById("drawer-scrim");

  function setDrawer(open) {
    if (!drawer) return;
    drawer.hidden = !open;
    document.body.classList.toggle("drawer-open", open);
    openBtn?.setAttribute("aria-expanded", String(open));
    if (open) closeBtn?.focus();
    else openBtn?.focus();
  }

  openBtn?.addEventListener("click", () => setDrawer(true));
  closeBtn?.addEventListener("click", () => setDrawer(false));
  scrim?.addEventListener("click", () => setDrawer(false));
  drawer?.querySelectorAll("[data-jump]").forEach((a) => {
    a.addEventListener("click", () => setDrawer(false));
  });
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && drawer && !drawer.hidden) setDrawer(false);
  });

  /* Live Chapter Rail & Bottom-Left Telemetry */
  const chapters = document.querySelectorAll("[data-chapter-idx]");
  const railTicks = document.querySelectorAll("[data-rail]");
  const hudChapter = document.getElementById("hud-chapter");

  if ("IntersectionObserver" in window && chapters.length) {
    const cio = new IntersectionObserver(
      (entries) => {
        entries.forEach((entry) => {
          if (!entry.isIntersecting) return;
          const idx = entry.target.dataset.chapterIdx;
          const name = entry.target.dataset.chapterName;
          railTicks.forEach((t) => t.classList.toggle("is-active", t.dataset.rail === idx));
          if (hudChapter && name) hudChapter.textContent = name;
        });
      },
      { rootMargin: "-40% 0px -45% 0px", threshold: 0 }
    );
    chapters.forEach((ch) => cio.observe(ch));
  }

  /* Scroll Reveal */
  const reduced = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  const reveals = document.querySelectorAll("[data-reveal]");
  if (reduced || !("IntersectionObserver" in window)) {
    reveals.forEach((el) => el.classList.add("is-in"));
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
      { threshold: 0.14 }
    );
    reveals.forEach((el) => io.observe(el));
  }

  /* Interactive Lab */
  const labCmd = document.getElementById("lab-cmd");
  const labTime = document.getElementById("lab-time");
  const labTerm = document.getElementById("lab-terminal");
  const labJson = document.getElementById("lab-json");
  const labVault = document.getElementById("lab-vault");
  const labSpinner = document.getElementById("lab-spinner");
  let activeSc = "detached";
  let spinTimer = null;

  function pulseSpinner() {
    if (!labSpinner) return;
    labSpinner.classList.add("is-running");
    clearTimeout(spinTimer);
    spinTimer = setTimeout(() => labSpinner.classList.remove("is-running"), 420);
  }

  function setLabView(view) {
    document.querySelectorAll("[data-view]").forEach((v) => {
      const on = v.dataset.view === view;
      v.classList.toggle("is-active", on);
      v.setAttribute("aria-selected", String(on));
    });
    if (labTerm) labTerm.hidden = view !== "terminal";
    if (labJson) labJson.hidden = view !== "json";
    if (labVault) labVault.hidden = view !== "vault";
  }

  function loadLab(key, animate = true) {
    const data = LAB_SCENARIOS[key];
    if (!data) return;
    activeSc = key;
    document.querySelectorAll("[data-sc]").forEach((t) => {
      const on = t.dataset.sc === key;
      t.classList.toggle("is-active", on);
      t.setAttribute("aria-selected", String(on));
    });
    if (animate) pulseSpinner();
    if (labCmd) labCmd.textContent = data.cmd;
    if (labTime) labTime.textContent = data.time;
    if (labTerm) renderLines(labTerm, data.lines);
    if (labJson) labJson.textContent = JSON.stringify(data.json, null, 2);
    if (labVault) labVault.textContent = data.vault;
    setLabView("terminal");
  }

  document.querySelectorAll("[data-sc]").forEach((b) => {
    b.addEventListener("click", () => loadLab(b.dataset.sc, true));
  });
  document.querySelectorAll("[data-view]").forEach((b) => {
    b.addEventListener("click", () => setLabView(b.dataset.view));
  });
  document.getElementById("lab-replay")?.addEventListener("click", () => {
    pulseSpinner();
    setLabView("terminal");
    if (labTerm) renderLines(labTerm, LAB_SCENARIOS[activeSc].lines);
  });
  document.getElementById("lab-undo")?.addEventListener("click", () => {
    pulseSpinner();
    setLabView("terminal");
    if (labTerm) renderLines(labTerm, LAB_SCENARIOS[activeSc].undo);
  });
  loadLab("detached", false);

  /* Install Switcher & Copy */
  const installEl = document.getElementById("install-cmd");
  document.querySelectorAll("[data-install]").forEach((tab) => {
    tab.addEventListener("click", () => {
      const key = tab.dataset.install;
      document.querySelectorAll("[data-install]").forEach((t) => {
        const on = t === tab;
        t.classList.toggle("is-active", on);
        t.setAttribute("aria-selected", String(on));
      });
      if (installEl && INSTALL_CMDS[key]) installEl.textContent = INSTALL_CMDS[key];
    });
  });

  document.querySelectorAll("[data-copy-from]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const src = document.getElementById(btn.dataset.copyFrom);
      if (src) copyText(src.textContent.trim(), btn);
    });
  });

  document.querySelectorAll(".cmd-row").forEach((row) => {
    row.addEventListener("click", () => copyText(row.dataset.copy || ""));
  });
})();
