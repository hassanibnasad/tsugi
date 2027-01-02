(() => {
  "use strict";

  const reduced = window.matchMedia("(prefers-reduced-motion: reduce)").matches;

  const INSTALL_CMDS = {
    ps: "irm https://raw.githubusercontent.com/hassanibnasad/tsugi/main/install.ps1 | iex",
    sh: "curl -fsSL https://raw.githubusercontent.com/hassanibnasad/tsugi/main/install.sh | sh",
    cmd: 'powershell -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/hassanibnasad/tsugi/main/install.ps1 | iex"',
    scoop: "scoop bucket add tsugi https://github.com/hassanibnasad/tsugi\nscoop install tsugi",
    cargo: "git clone https://github.com/hassanibnasad/tsugi.git\ncd tsugi\ncargo build --release",
  };

  const CHANNELS = {
    detached: {
      num: "CH 01",
      cmd: "$ tsugi fix",
      badge: "1.4ms · TIER-0",
      lines: [
        ["ct-dim",  "[probe.rs · 4ms]     DETACHED_HEAD @ 8f2c1a9 · 2 commits ahead"],
        ["ct-gold", "[tier0.rs · 1.4ms]   pattern hit: detached_head_with_commits"],
        ["ct-dim",  "[inference_router]   LLM skipped — instant deterministic rule"],
        ["ct-gold", "[safety_vault.rs]    snapshot -> refs/tsugi/snapshots/20270103-d2k"],
        ["ct-blue", "  1/1  git switch -c rescued/8f2c1a9"],
        ["ct-ok",   "✓ 2 commits anchored safely on rescued/8f2c1a9."],
      ],
      undo: [
        ["ct-gold", "$ tsugi undo"],
        ["ct-blue", "  git update-ref --no-deref HEAD 8f2c1a9"],
        ["ct-ok",   "✓ Restored detached HEAD 8f2c1a9."],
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
      num: "CH 02",
      cmd: '$ tsugi fix --yes "force push main"',
      badge: "6ms · BLOCKED",
      lines: [
        ["ct-dim",  "[probe.rs · 5ms]     branch=main (protected) · diverged +1/-3"],
        ["ct-red",  "[guardrail.rs]       BLOCKED: force-push on protected 'main'"],
        ["ct-dim",  "                     locked: main, master, release/*"],
        ["ct-dim",  "                     feature --force -> --force-with-lease"],
        ["ct-gold", "  override           allow_protected_branch_rewrite: true"],
        ["ct-ok",   "✓ Zero mutations executed."],
      ],
      undo: [
        ["ct-dim", "$ tsugi undo"],
        ["ct-ok",  "Nothing to undo — halted pre-execution."],
      ],
      json: {
        root_cause: "Requested force-push targets protected branch 'main'",
        risk_tier: "HISTORY_REWRITE",
        execution_steps: [{ cmd: "git status --short --branch", explanation: "Halted unsafe rewrite", requires_confirmation: true }],
        rollback_cmd: "none (blocked pre-execution)",
      },
      vault: "STATUS         HALTED BEFORE SNAPSHOT\nLOCKED REFS    main, master, release/*\nAUTO-CONFIRM   --yes refused without --force-dangerous",
    },
    lockfile: {
      num: "CH 03",
      cmd: '$ tsugi fix "resolve Cargo.lock conflict"',
      badge: "1.1ms + verify",
      lines: [
        ["ct-dim",  "[probe.rs · 6ms]     conflicts=1 · path=Cargo.lock"],
        ["ct-gold", "[conflict_facts.rs]  canonical lockfile matched (1 of 11)"],
        ["ct-dim",  "[merge_resolver]     deterministic regen — zero LLM tokens"],
        ["ct-gold", "[safety_vault.rs]    saved :1: base, :2: ours, :3: theirs"],
        ["ct-blue", "  1/2  git checkout --ours -- Cargo.lock"],
        ["ct-blue", "  2/2  cargo generate-lockfile"],
        ["ct-ok",   "✓ Cargo.lock regenerated cleanly. Verify passed."],
      ],
      undo: [
        ["ct-gold", "$ tsugi undo"],
        ["ct-blue", "  restore unmerged index stages (:1:, :2:, :3:)"],
        ["ct-ok",   "✓ Exact conflict state restored."],
      ],
      json: {
        root_cause: "Merge conflict inside canonical lockfile Cargo.lock",
        risk_tier: "MUTATING_SAFE",
        execution_steps: [
          { cmd: "git checkout --ours -- Cargo.lock", explanation: "Clear markers", requires_confirmation: false },
          { cmd: "cargo generate-lockfile", explanation: "Regenerate dependency graph", requires_confirmation: false },
        ],
        rollback_cmd: "tsugi undo",
      },
      vault: "LOCKFILES      11 canonical formats supported\nINDEX STAGES   :1: ancestor, :2: ours, :3: theirs\nREPAIR LOOP    bounded 2..=4 iterations on verify failure",
    },
    rebase: {
      num: "CH 04",
      cmd: '$ tsugi fix "my rebase failed with conflicts"',
      badge: "~0.4s · LOCAL SLM",
      lines: [
        ["ct-dim",  "[probe.rs · 7ms]     REBASE_IN_PROGRESS · conflicts=1 · dirty=2"],
        ["ct-dim",  "[daemon.rs]          llama-server warm (tsugi-1.5b-q8_0.gguf)"],
        ["ct-gold", "[engine.rs]          tsugi_plan.gbnf · risk=MUTATING_SAFE"],
        ["ct-gold", "[safety_vault.rs]    3-parent snapshot -> refs/tsugi/snapshots/..."],
        ["ct-blue", "  1/2  git stash push -u -m 'pre-rebase snapshot'"],
        ["ct-blue", "  2/2  git rebase origin/main"],
        ["ct-ok",   "✓ Rebase resolved cleanly. Zero files lost."],
      ],
      undo: [
        ["ct-gold", "$ tsugi undo"],
        ["ct-blue", "  restore HEAD, branch tips, dirty worktree & conflict op"],
        ["ct-ok",   "✓ Pre-fix state restored in 12ms."],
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
      num: "CH 05",
      cmd: "$ tsugi split --dry-run",
      badge: "~0.3s · GBNF",
      lines: [
        ["ct-dim",  "[probe.rs · 6ms]     modified=5 · untracked=1 · scratch=1"],
        ["ct-gold", "[split_inference]    tsugi_split.gbnf · 2 atomic clusters"],
        ["ct-blue", "  Cluster 1: feat(parser): handle empty header edge case"],
        ["ct-dim",  "    src/parser.rs · tests/parser_edge.rs"],
        ["ct-blue", "  Cluster 2: docs(readme): add cmd one-line installer"],
        ["ct-dim",  "    README.md"],
        ["ct-ok",   "✓ Scratch debug.log left unstaged."],
      ],
      undo: [
        ["ct-dim", "$ tsugi undo"],
        ["ct-ok",  "Nothing to undo — --dry-run modifies zero files."],
      ],
      json: {
        root_cause: "Unrelated edits ready to partition into atomic commits",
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
      btn.textContent = "OK!";
      btn.classList.add("is-copied");
      setTimeout(() => {
        btn.textContent = orig;
        btn.classList.remove("is-copied");
      }, 1300);
    }
    showToast("COPIED!");
  }

  /* Lettra-inspired glyph scramble reveal for CRT command label */
  const GLYPHS = "01#_<>[]次/";
  let scrambleTimer = null;
  function scrambleText(el, target) {
    if (!el) return;
    clearInterval(scrambleTimer);
    if (reduced) {
      el.textContent = target;
      return;
    }
    let frame = 0;
    const total = Math.max(8, target.length);
    scrambleTimer = setInterval(() => {
      frame += 2;
      let out = "";
      for (let i = 0; i < target.length; i++) {
        if (i < frame || target[i] === " ") out += target[i];
        else out += GLYPHS[(i + frame) % GLYPHS.length];
      }
      el.textContent = out;
      if (frame >= total) {
        el.textContent = target;
        clearInterval(scrambleTimer);
      }
    }, 18);
  }

  /* Scroll progress strip */
  const prog = document.getElementById("issue-progress");
  function updateProgress() {
    if (!prog) return;
    const max = Math.max(1, document.documentElement.scrollHeight - window.innerHeight);
    prog.style.width = `${Math.min(100, Math.max(0, (window.scrollY / max) * 100)).toFixed(2)}%`;
  }
  window.addEventListener("scroll", updateProgress, { passive: true });
  updateProgress();

  /* Pop-in reveal */
  const pops = document.querySelectorAll("[data-pop]");
  if (reduced || !("IntersectionObserver" in window)) {
    pops.forEach((el) => el.classList.add("is-in"));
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
      { threshold: 0.12 }
    );
    pops.forEach((el) => io.observe(el));
  }

  /* CRT TV Channels */
  const crtReadout = document.getElementById("crt-ch-readout");
  const crtCmd = document.getElementById("crt-cmd");
  const crtBadge = document.getElementById("crt-badge");
  const crtTerm = document.getElementById("crt-terminal");
  const crtJson = document.getElementById("crt-json");
  const crtVault = document.getElementById("crt-vault");
  let activeCh = "detached";

  function renderLines(el, lines) {
    el.textContent = "";
    lines.forEach(([cls, text]) => {
      const span = document.createElement("span");
      span.className = cls;
      span.style.display = "block";
      span.textContent = text;
      el.appendChild(span);
    });
  }

  function setTvView(view) {
    document.querySelectorAll("[data-view]").forEach((b) => {
      const on = b.dataset.view === view;
      b.classList.toggle("is-active", on);
      b.setAttribute("aria-selected", String(on));
    });
    if (crtTerm) crtTerm.hidden = view !== "terminal";
    if (crtJson) crtJson.hidden = view !== "json";
    if (crtVault) crtVault.hidden = view !== "vault";
  }

  function tuneChannel(key, animate = true) {
    const ch = CHANNELS[key];
    if (!ch) return;
    activeCh = key;
    document.querySelectorAll("[data-ch]").forEach((b) => {
      const on = b.dataset.ch === key;
      b.classList.toggle("is-active", on);
      b.setAttribute("aria-selected", String(on));
    });
    if (crtReadout) crtReadout.textContent = ch.num;
    if (crtBadge) crtBadge.textContent = ch.badge;
    if (animate) scrambleText(crtCmd, ch.cmd);
    else if (crtCmd) crtCmd.textContent = ch.cmd;
    if (crtTerm) renderLines(crtTerm, ch.lines);
    if (crtJson) crtJson.textContent = JSON.stringify(ch.json, null, 2);
    if (crtVault) crtVault.textContent = ch.vault;
    setTvView("terminal");
  }

  document.querySelectorAll("[data-ch]").forEach((b) => {
    b.addEventListener("click", () => tuneChannel(b.dataset.ch, true));
  });
  document.querySelectorAll("[data-view]").forEach((b) => {
    b.addEventListener("click", () => setTvView(b.dataset.view));
  });
  document.getElementById("tv-replay")?.addEventListener("click", () => tuneChannel(activeCh, true));
  document.getElementById("tv-undo")?.addEventListener("click", () => {
    setTvView("terminal");
    if (crtTerm) renderLines(crtTerm, CHANNELS[activeCh].undo);
    scrambleText(crtCmd, "$ tsugi undo");
  });
  tuneChannel("detached", false);

  /* Install Switchers & Copy */
  document.querySelectorAll("[data-install-target]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const target = btn.dataset.installTarget;
      const key = btn.dataset.installKey;
      if (!target || !INSTALL_CMDS[key]) return;
      document.querySelectorAll(`[data-install-target="${target}"]`).forEach((t) => {
        const on = t === btn;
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

  document.querySelectorAll(".index-card").forEach((card) => {
    card.addEventListener("click", () => copyText(card.dataset.copy || ""));
  });
})();
