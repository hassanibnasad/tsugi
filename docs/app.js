/* ==========================================================================
   TSUGI (次) v0.4.0 — Interactive Showcase Engine
   Scroll choreography, perspective simulator (6 scenarios + undo),
   4-layer architecture & risk tier inspectors, CLI command filter,
   OS installer switcher, index drawer, and accessibility controls.
   ========================================================================== */

(function initTsugiShowcase() {
  "use strict";

  const reducedMotionQuery = window.matchMedia("(prefers-reduced-motion: reduce)");
  const coarsePointerQuery = window.matchMedia("(pointer: coarse)");

  function isReducedMotion() {
    return reducedMotionQuery.matches;
  }

  /* ------------------------------------------------------------------------
     Toast & Safe Clipboard
     ------------------------------------------------------------------------ */
  const toastEl = document.getElementById("toast");
  let toastTimer = null;

  function showToast(msg) {
    if (!toastEl) return;
    toastEl.textContent = msg;
    toastEl.hidden = false;
    if (toastTimer) window.clearTimeout(toastTimer);
    toastTimer = window.setTimeout(() => {
      toastEl.hidden = true;
    }, 2200);
  }

  async function copyText(text, label) {
    try {
      if (navigator.clipboard && window.isSecureContext) {
        await navigator.clipboard.writeText(text);
      } else {
        const ta = document.createElement("textarea");
        ta.value = text;
        ta.setAttribute("readonly", "");
        ta.style.position = "fixed";
        ta.style.left = "-9999px";
        document.body.appendChild(ta);
        ta.select();
        document.execCommand("copy");
        document.body.removeChild(ta);
      }
      showToast(label ? `COPIED: ${label}` : "COPIED TO CLIPBOARD");
    } catch (_) {
      showToast("COPY READY");
    }
  }

  /* ------------------------------------------------------------------------
     Scroll Progress, Polarity Sync & Chapter 01 Fracture Seam Drawing
     ------------------------------------------------------------------------ */
  const scrollRailFill = document.getElementById("scroll-rail-fill");
  const activeChapterLabel = document.getElementById("active-chapter-label");
  const chapters = Array.from(document.querySelectorAll(".chapter[data-chapter]"));

  const narrativeStage = document.getElementById("narrative-stage");
  const fractureGoldSeam = document.getElementById("fracture-gold-seam");
  const fractureGoldBranch = document.getElementById("fracture-gold-branch");
  const narrativePct = document.getElementById("narrative-pct");
  const narrativeStateLabel = document.getElementById("narrative-state-label");
  const narrativeActs = Array.from(document.querySelectorAll(".narrative-act"));

  let seamLen = 0;
  let branchLen = 0;

  if (fractureGoldSeam && typeof fractureGoldSeam.getTotalLength === "function") {
    seamLen = fractureGoldSeam.getTotalLength();
    fractureGoldSeam.style.strokeDasharray = `${seamLen}`;
  }
  if (fractureGoldBranch && typeof fractureGoldBranch.getTotalLength === "function") {
    branchLen = fractureGoldBranch.getTotalLength();
    fractureGoldBranch.style.strokeDasharray = `${branchLen}`;
  }

  let scrollTicking = false;

  function updateScrollChoreography() {
    scrollTicking = false;
    const scrollTop = window.scrollY || window.pageYOffset || 0;
    const maxScroll = Math.max(1, document.documentElement.scrollHeight - window.innerHeight);
    const pct = Math.max(0, Math.min(100, (scrollTop / maxScroll) * 100));

    if (scrollRailFill) {
      scrollRailFill.style.width = `${pct.toFixed(2)}%`;
    }

    // Active chapter & polarity detection behind the fixed top corner chrome
    const probeY = 36;
    let activeChapter = chapters[0] || null;
    for (let i = 0; i < chapters.length; i++) {
      const rect = chapters[i].getBoundingClientRect();
      if (rect.top <= probeY && rect.bottom > probeY) {
        activeChapter = chapters[i];
        break;
      }
    }

    if (activeChapter) {
      const polarity = activeChapter.getAttribute("data-polarity") || "dark";
      const label = activeChapter.getAttribute("data-chapter") || "[00] MONOLITH";
      if (document.documentElement.getAttribute("data-polarity") !== polarity) {
        document.documentElement.setAttribute("data-polarity", polarity);
      }
      if (activeChapterLabel && activeChapterLabel.textContent !== label) {
        activeChapterLabel.textContent = label;
      }
    }

    // Chapter 01 scroll-scrubbed repair narrative
    if (narrativeStage) {
      const rect = narrativeStage.getBoundingClientRect();
      const totalTravel = Math.max(1, rect.height + window.innerHeight * 0.35);
      const rawProgress = (window.innerHeight * 0.78 - rect.top) / totalTravel;
      const p = isReducedMotion() ? 1 : Math.max(0, Math.min(1, rawProgress));

      narrativeStage.style.setProperty("--p", p.toFixed(3));

      if (fractureGoldSeam && seamLen > 0) {
        fractureGoldSeam.style.strokeDashoffset = `${(seamLen * (1 - p)).toFixed(2)}`;
      }
      if (fractureGoldBranch && branchLen > 0) {
        const bp = Math.max(0, Math.min(1, (p - 0.35) / 0.65));
        fractureGoldBranch.style.strokeDashoffset = `${(branchLen * (1 - bp)).toFixed(2)}`;
      }
      if (narrativePct) {
        narrativePct.textContent = `${String(Math.round(p * 100)).padStart(2, "0")}%`;
      }

      let activeActIdx = 0;
      let stateText = "01 / PROBE";
      if (p >= 0.66) {
        activeActIdx = 2;
        stateText = "03 / SAFETYVAULT";
      } else if (p >= 0.33) {
        activeActIdx = 1;
        stateText = "02 / JOINERY";
      }

      if (narrativeStateLabel) {
        narrativeStateLabel.textContent = stateText;
      }
      narrativeActs.forEach((act, idx) => {
        act.classList.toggle("is-active", idx === activeActIdx);
      });
    }
  }

  function requestScrollTick() {
    if (!scrollTicking) {
      scrollTicking = true;
      window.requestAnimationFrame(updateScrollChoreography);
    }
  }

  window.addEventListener("scroll", requestScrollTick, { passive: true });
  window.addEventListener("resize", requestScrollTick);
  reducedMotionQuery.addEventListener("change", updateScrollChoreography);

  /* ------------------------------------------------------------------------
     Architectural Index Drawer
     ------------------------------------------------------------------------ */
  const indexTrigger = document.getElementById("index-trigger");
  const indexDrawer = document.getElementById("index-drawer");
  const indexDrawerPanel = indexDrawer ? indexDrawer.querySelector(".index-drawer-panel") : null;
  const indexBackdrop = document.getElementById("index-backdrop");
  const indexClose = document.getElementById("index-close");
  const drawerCloseLinks = Array.from(document.querySelectorAll("[data-close-drawer]"));
  const backgroundRegions = [
    document.getElementById("corner-chrome"),
    document.getElementById("main"),
    document.querySelector(".peripheral-rail"),
  ].filter(Boolean);

  function getDrawerFocusable() {
    if (!indexDrawerPanel) return [];
    return Array.from(
      indexDrawerPanel.querySelectorAll(
        'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])'
      )
    ).filter((el) => {
      if (el.hasAttribute("hidden")) return false;
      const st = window.getComputedStyle(el);
      return st.display !== "none" && st.visibility !== "hidden";
    });
  }

  function setBackgroundInert(isInert) {
    backgroundRegions.forEach((el) => {
      if ("inert" in el) {
        el.inert = isInert;
      }
    });
  }

  function openDrawer() {
    if (!indexDrawer || !indexTrigger) return;
    indexDrawer.hidden = false;
    indexTrigger.setAttribute("aria-expanded", "true");
    setBackgroundInert(true);
    if (indexClose) indexClose.focus();
  }

  function closeDrawer() {
    if (!indexDrawer || !indexTrigger) return;
    if (indexDrawer.hidden) return;
    indexDrawer.hidden = true;
    indexTrigger.setAttribute("aria-expanded", "false");
    setBackgroundInert(false);
    indexTrigger.focus();
  }

  if (indexTrigger) {
    indexTrigger.addEventListener("click", () => {
      if (indexDrawer && indexDrawer.hidden) openDrawer();
      else closeDrawer();
    });
  }
  if (indexClose) indexClose.addEventListener("click", closeDrawer);
  if (indexBackdrop) indexBackdrop.addEventListener("click", closeDrawer);
  drawerCloseLinks.forEach((el) => el.addEventListener("click", closeDrawer));

  document.addEventListener("keydown", (ev) => {
    if (!indexDrawer || indexDrawer.hidden) return;

    if (ev.key === "Escape") {
      closeDrawer();
      return;
    }

    if (ev.key === "Tab") {
      const focusable = getDrawerFocusable();
      if (!focusable.length) {
        ev.preventDefault();
        return;
      }
      const first = focusable[0];
      const last = focusable[focusable.length - 1];
      if (ev.shiftKey) {
        if (document.activeElement === first || !indexDrawerPanel.contains(document.activeElement)) {
          ev.preventDefault();
          last.focus();
        }
      } else if (document.activeElement === last || !indexDrawerPanel.contains(document.activeElement)) {
        ev.preventDefault();
        first.focus();
      }
    }
  });

  /* ------------------------------------------------------------------------
     Quick OS Install (Hero) & Full OS Installer (Chapter 05)
     ------------------------------------------------------------------------ */
  const INSTALL_OPTIONS = {
    pwsh: {
      cmd: "irm https://raw.githubusercontent.com/hassanibnasad/tsugi/main/install.ps1 | iex",
      note: "Verifies GitHub release SHA-256 checksum, installs tsugi + git-tsugi into ~/.local/bin, and updates PATH cleanly.",
    },
    unix: {
      cmd: "curl -fsSL https://raw.githubusercontent.com/hassanibnasad/tsugi/main/install.sh | sh",
      note: "Detects macOS (Apple Silicon / Intel) or Linux x86_64, verifies .sha256 digest, and installs both tsugi and git-tsugi.",
    },
    cmd: {
      cmd: 'powershell -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/hassanibnasad/tsugi/main/install.ps1 | iex"',
      note: "Runs the verified PowerShell installer directly from Windows Command Prompt without changing system policy.",
    },
    scoop: {
      cmd: "scoop bucket add tsugi https://github.com/hassanibnasad/tsugi\nscoop install tsugi",
      note: "Installs via Scoop on Windows (Homebrew & WinGet manifests are also included under packaging/).",
    },
    source: {
      cmd: "git clone https://github.com/hassanibnasad/tsugi.git\ncd tsugi && cargo build --release",
      note: "Builds crates/tsugi-cli and crates/tsugi-core with Rust Edition 2024 and vendored libgit2.",
    },
  };

  const quickTabs = Array.from(document.querySelectorAll("[data-quick-os]"));
  const quickCode = document.getElementById("quick-cmd-code");
  const quickCopy = document.getElementById("quick-cmd-copy");

  quickTabs.forEach((btn) => {
    btn.addEventListener("click", () => {
      const key = btn.getAttribute("data-quick-os");
      const entry = INSTALL_OPTIONS[key];
      if (!entry) return;
      quickTabs.forEach((t) => {
        const active = t === btn;
        t.classList.toggle("is-active", active);
        t.setAttribute("aria-selected", active ? "true" : "false");
      });
      if (quickCode) quickCode.textContent = entry.cmd.replace(/\n/g, " && ");
    });
  });

  if (quickCopy && quickCode) {
    quickCopy.addEventListener("click", () => copyText(quickCode.textContent || "", "INSTALL COMMAND"));
  }

  const installTabs = Array.from(document.querySelectorAll("[data-install]"));
  const installCode = document.getElementById("install-code");
  const installNote = document.getElementById("install-note");
  const installCopyBtn = document.getElementById("install-copy-btn");

  installTabs.forEach((btn) => {
    btn.addEventListener("click", () => {
      const key = btn.getAttribute("data-install");
      const entry = INSTALL_OPTIONS[key];
      if (!entry) return;
      installTabs.forEach((t) => {
        const active = t === btn;
        t.classList.toggle("is-active", active);
        t.setAttribute("aria-selected", active ? "true" : "false");
      });
      if (installCode) installCode.textContent = entry.cmd;
      if (installNote) installNote.textContent = entry.note;
    });
  });

  if (installCopyBtn && installCode) {
    installCopyBtn.addEventListener("click", () => copyText(installCode.textContent || "", "INSTALL COMMAND"));
  }

  /* ------------------------------------------------------------------------
     Chapter 02 — Interactive Perspective Simulator (6 Scenarios + Undo)
     ------------------------------------------------------------------------ */
  const SCENARIOS = {
    rebase: {
      route: "ROUTE: LOCAL 1.5B · TSUGI_PLAN.GBNF",
      risk: "MUTATING_SAFE",
      cmd: 'tsugi fix "my rebase failed with conflicts"',
      schemaLabel: "SCHEMA: GRAMMARS/TSUGI_PLAN.GBNF",
      lines: [
        { text: "[probe.rs] libgit2 inspected .git/ in 6.4ms -> REBASE_INTERACTIVE paused at 2/4", tone: "muted" },
        { text: "[probe.rs] Unmerged blobs (:1: base, :2: ours, :3: theirs) in src/auth.rs", tone: "muted" },
        { text: "[safety_vault.rs] Created 3-parent snapshot refs/tsugi/snapshots/20270102-174201", tone: "gold" },
        { text: "[daemon.rs] llama-server (b4800, tsugi-1.5b-q8_0.gguf) constrained by tsugi_plan.gbnf", tone: "muted" },
        { text: "[plan] Risk Tier: MUTATING_SAFE -> 2 verified steps", tone: "gold" },
        { text: "  1. git checkout --ours src/auth.rs && git add src/auth.rs", tone: "default" },
        { text: "  2. git rebase --continue", tone: "default" },
        { text: "[ledger.sqlite] Recorded op_id=412 · Rollback ready via `tsugi undo`", tone: "gold" },
      ],
      undoLines: [
        { text: "$ tsugi undo", tone: "gold" },
        { text: "[ledger.sqlite] Loaded snapshot refs/tsugi/snapshots/20270102-174201", tone: "muted" },
        { text: "[safety_vault.rs] Restoring .git/rebase-merge metadata, index stages (:1:/:2:/:3:), and refs/heads/*", tone: "default" },
        { text: "[undo] Repository restored atomically to pre-fix state (0 bytes lost).", tone: "gold" },
      ],
      json: {
        root_cause: "Interactive rebase paused on conflict in src/auth.rs (step 2/4)",
        risk_tier: "MUTATING_SAFE",
        execution_steps: [
          {
            cmd: "git checkout --ours src/auth.rs && git add src/auth.rs",
            explanation: "Stage reconciled hunk for src/auth.rs after inspecting :1:/:2:/:3: blobs",
            requires_confirmation: false,
          },
          {
            cmd: "git rebase --continue",
            explanation: "Resume paused interactive rebase onto updated base",
            requires_confirmation: false,
          },
        ],
        rollback_cmd: "tsugi undo",
        confidence: 0.98,
      },
      vault: [
        { label: "SNAPSHOT REF", val: "refs/tsugi/snapshots/20270102-174201" },
        { label: "3-PARENT TREE", val: "P1: HEAD (9d4c2e1) · P2: Index (:1:/:2:/:3:) · P3: Untracked Worktree" },
        { label: "BRANCH TIPS PINNED", val: "refs/heads/feat/session-auth -> 9d4c2e1 · refs/heads/main -> a18f02b" },
        { label: "ONGOING OP METADATA", val: ".git/rebase-merge/ (head-name, onto, msgnum=2, end=4)" },
      ],
    },
    detached: {
      route: "ROUTE: TIER-0 FAST-PATH (<2MS · NO LLM)",
      risk: "MUTATING_SAFE",
      cmd: "tsugi fix",
      schemaLabel: "SCHEMA: DETERMINISTIC TIER-0 REPOSTATE (NO LLM)",
      lines: [
        { text: "[probe.rs] libgit2 inspected .git/ in 4.1ms -> HEAD detached at 7e31b40 (2 ahead)", tone: "muted" },
        { text: "[tier0.rs] Matched canonical scenario: DETACHED_HEAD_WITH_UNREACHABLE_COMMITS (<2ms)", tone: "gold" },
        { text: "[safety_vault.rs] Pinned detached HEAD tip 7e31b40 in refs/tsugi/snapshots/20270102-174310", tone: "gold" },
        { text: "[tier0] Executing deterministic rescue without invoking LLM:", tone: "default" },
        { text: "  1. git switch -c rescue/detached-7e31b40", tone: "default" },
        { text: "[ledger.sqlite] Attached branch rescue/detached-7e31b40 · 2 commits preserved", tone: "gold" },
      ],
      undoLines: [
        { text: "$ tsugi undo", tone: "gold" },
        { text: "[safety_vault.rs] git update-ref --no-deref HEAD 7e31b40", tone: "default" },
        { text: "[safety_vault.rs] Removed temporary branch rescue/detached-7e31b40", tone: "muted" },
        { text: "[undo] Restored exact detached HEAD state at 7e31b40.", tone: "gold" },
      ],
      json: {
        engine_path: "tier0_fast_path",
        latency_ms: 1.4,
        llm_invoked: false,
        repo_state: {
          head_detached: true,
          head_oid: "7e31b40",
          ahead_commits: 2,
          dirty_files: 0,
        },
        tier0_rule: "DETACHED_HEAD_WITH_UNREACHABLE_COMMITS",
        risk_tier: "MUTATING_SAFE",
        action: "git switch -c rescue/detached-7e31b40",
      },
      vault: [
        { label: "SNAPSHOT REF", val: "refs/tsugi/snapshots/20270102-174310" },
        { label: "DETACHED HEAD TARGET", val: "7e31b40 (restored via git update-ref --no-deref HEAD)" },
        { label: "BRANCH TIPS PINNED", val: "refs/heads/main -> a18f02b" },
        { label: "LEDGER ENTRY", val: "op_id=413 · tier0_rule=DETACHED_HEAD_WITH_UNREACHABLE_COMMITS" },
      ],
    },
    protected: {
      route: "ROUTE: GUARDRAIL.RS · POLICY BLOCKED",
      risk: "HISTORY_REWRITE",
      cmd: 'tsugi fix --yes "force push main"',
      schemaLabel: "SCHEMA: GRAMMARS/TSUGI_PLAN.GBNF + GUARDRAIL POLICY",
      lines: [
        { text: "[probe.rs] Active branch: main (protected pattern: main, master, release/*)", tone: "muted" },
        { text: "[daemon.rs] Candidate plan classified as risk_tier: HISTORY_REWRITE", tone: "muted" },
        { text: "[guardrail.rs] BLOCKED: protected branch rewrite forbidden (allow_protected_branch_rewrite=false)", tone: "warn" },
        { text: "[guardrail.rs] NOTE: --yes alone does NOT override HISTORY_REWRITE without --force-dangerous", tone: "warn" },
        { text: "[guardrail.rs] Safe alternative proposed: create feature branch or use --force-with-lease on non-protected ref", tone: "gold" },
      ],
      undoLines: [
        { text: "$ tsugi undo", tone: "gold" },
        { text: "[ledger.sqlite] No mutation occurred; guardrail prevented execution before modifying refs/heads/main.", tone: "gold" },
      ],
      json: {
        root_cause: "User requested forced history overwrite on protected branch main",
        risk_tier: "HISTORY_REWRITE",
        execution_steps: [
          {
            cmd: "git push --force-with-lease origin feat/safe-sync",
            explanation: "Guardrail blocked rewrite on protected main and rewrote --force to --force-with-lease",
            requires_confirmation: true,
          },
        ],
        rollback_cmd: "tsugi undo",
        guardrail_policy: {
          protected_branches: ["main", "master", "release/*"],
          allow_protected_branch_rewrite: false,
          blocked: true,
          requires_force_dangerous_flag: true,
        },
      },
      vault: [
        { label: "GUARDRAIL VERDICT", val: "EXECUTION HALTED · ZERO REFS MODIFIED" },
        { label: "PROTECTED MATCH", val: "refs/heads/main matches [main, master, release/*]" },
        { label: "FLAG GATE", val: "--yes ignored for HISTORY_REWRITE without --force-dangerous" },
        { label: "FORCE REWRITE RULE", val: "Feature branch --force automatically rewritten to --force-with-lease" },
      ],
    },
    lockfile: {
      route: "ROUTE: LAYER 2 DETERMINISTIC LOCKFILE REGEN",
      risk: "MUTATING_SAFE",
      cmd: "tsugi fix",
      schemaLabel: "SCHEMA: DETERMINISTIC CONFLICT_FACTS.RS (NO LLM)",
      lines: [
        { text: "[probe.rs] Detected unmerged canonical lockfile: Cargo.lock (28 conflict hunks)", tone: "muted" },
        { text: "[conflict_facts.rs] Matched Cargo.lock in 11-lockfile registry (zero LLM tokens used)", tone: "gold" },
        { text: "[safety_vault.rs] Captured conflict metadata + unmerged index stages under refs/tsugi/snapshots/", tone: "gold" },
        { text: "[tier0.rs] Regenerating deterministically: cargo generate-lockfile", tone: "default" },
        { text: "[tier0.rs] Verified clean index: git add Cargo.lock (0 conflict markers remaining)", tone: "gold" },
      ],
      undoLines: [
        { text: "$ tsugi undo", tone: "gold" },
        { text: "[safety_vault.rs] Restored pre-resolution Cargo.lock and unmerged :1:/:2:/:3: stages", tone: "default" },
        { text: "[undo] Lockfile conflict state restored identically.", tone: "gold" },
      ],
      json: {
        engine_path: "deterministic_lockfile_handler",
        llm_invoked: false,
        matched_lockfile: "Cargo.lock",
        supported_lockfiles: [
          "Cargo.lock",
          "package-lock.json",
          "pnpm-lock.yaml",
          "yarn.lock",
          "bun.lock",
          "bun.lockb",
          "poetry.lock",
          "Pipfile.lock",
          "uv.lock",
          "go.sum",
          "Gemfile.lock",
        ],
        verification: "cargo generate-lockfile && zero_conflict_markers == true",
        risk_tier: "MUTATING_SAFE",
      },
      vault: [
        { label: "SNAPSHOT REF", val: "refs/tsugi/snapshots/20270102-174419" },
        { label: "CONFLICT METADATA", val: "Saved .git/MERGE_HEAD + unmerged Cargo.lock stages (:1:/:2:/:3:)" },
        { label: "RULE A1B & IMPORTS", val: "Sibling deterministic pre-resolvers active in conflict_facts.rs" },
        { label: "TOKENS CONSUMED", val: "0 tokens (pure Rust deterministic execution)" },
      ],
    },
    recover: {
      route: "ROUTE: RECOVER.RS · REFLOG + FSCK (ZERO-MODEL)",
      risk: "READ_ONLY",
      cmd: "tsugi recover --limit 20",
      schemaLabel: "SCHEMA: DETERMINISTIC RECOVER.RS OUTPUT",
      lines: [
        { text: "[recover.rs] Scanning git reflog & git fsck --unreachable --no-reflogs...", tone: "muted" },
        { text: "  01  4b92c11  2027-01-02 16:12  dangling commit  feat(vault): preserve executable mode", tone: "gold" },
        { text: "  02  c08a5d4  2027-01-02 14:40  reflog HEAD@{4}  wip: temporary parser bench", tone: "default" },
        { text: "[recover.rs] 2 recoverable commits indexed (READ_ONLY · 0 refs mutated)", tone: "gold" },
        { text: "  Hint: run `git cherry-pick 4b92c11` or `git branch rescue/4b92c11 4b92c11`", tone: "muted" },
      ],
      undoLines: [
        { text: "$ tsugi undo", tone: "gold" },
        { text: "[recover.rs] tsugi recover is READ_ONLY — working tree and refs were never modified.", tone: "gold" },
      ],
      json: {
        command: "tsugi recover --limit 20",
        risk_tier: "READ_ONLY",
        llm_invoked: false,
        candidates: [
          {
            oid: "4b92c11",
            source: "fsck_dangling_commit",
            subject: "feat(vault): preserve executable mode",
            timestamp: "2027-01-02T16:12:00Z",
          },
          {
            oid: "c08a5d4",
            source: "reflog_HEAD@{4}",
            subject: "wip: temporary parser bench",
            timestamp: "2027-01-02T14:40:00Z",
          },
        ],
      },
      vault: [
        { label: "MODE", val: "READ_ONLY · Works with zero downloaded GGUF models" },
        { label: "SOURCES SCANNED", val: "git reflog + git fsck --unreachable --no-reflogs" },
        { label: "SAFETY SNAPSHOT", val: "Not required (zero index/ref mutations)" },
        { label: "RECOVERY TARGETS", val: "2 orphaned commits ready for branch attach or cherry-pick" },
      ],
    },
    split: {
      route: "ROUTE: SPLIT_INFERENCE · TSUGI_SPLIT.GBNF",
      risk: "READ_ONLY",
      cmd: "tsugi split --dry-run",
      schemaLabel: "SCHEMA: GRAMMARS/TSUGI_SPLIT.GBNF",
      lines: [
        { text: "[probe.rs] Detected 5 modified files across 2 logical concerns + 1 scratch file (.env.local)", tone: "muted" },
        { text: "[split_inference.rs] Enforcing tsugi_split.gbnf (Conventional Commits schema)", tone: "muted" },
        { text: "  Commit 1: feat(vault): snapshot conflict metadata [src/safety_vault.rs, tests/vault_tx.rs]", tone: "gold" },
        { text: "  Commit 2: docs(readme): document local ~/.tsugi layout [README.md, CHANGELOG.md]", tone: "gold" },
        { text: "[tier0_split.rs] Excluded scratch artifact from commit plan: .env.local", tone: "muted" },
        { text: "[dry-run] Zero commits created. Re-run `tsugi split` to apply with SafetyVault snapshot.", tone: "default" },
      ],
      undoLines: [
        { text: "$ tsugi undo", tone: "gold" },
        { text: "[split] --dry-run made no changes; if applied, `tsugi undo` resets HEAD and restores unstaged diff.", tone: "gold" },
      ],
      json: {
        summary: "Partition dirty working tree into vault metadata fix and documentation update.",
        commits: [
          {
            commit_type: "feat",
            scope: "vault",
            message: "snapshot conflict metadata before batch apply.",
            explanation: "Groups safety vault implementation with its transactional integration test.",
            files: ["src/safety_vault.rs", "tests/vault_tx.rs"],
          },
          {
            commit_type: "docs",
            scope: "readme",
            message: "document local ~/.tsugi storage layout.",
            explanation: "Isolates documentation updates from Rust core changes.",
            files: ["README.md", "CHANGELOG.md"],
          },
        ],
      },
      vault: [
        { label: "SCRATCH EXCLUSION", val: ".env.local (*.log, *.tmp, .env.local remain uncommitted)" },
        { label: "REMAINDER RECONCILIATION", val: "100% of non-scratch dirty files deterministically assigned" },
        { label: "DRY-RUN STATE", val: "Preview only · 0 commits written until confirmed" },
        { label: "GRAMMAR", val: "grammars/tsugi_split.gbnf (9 Conventional Commit types)" },
      ],
    },
  };

  let activeScenarioKey = "rebase";
  let activeInspectKey = "terminal";
  let replayTimers = [];

  const simConsole = document.getElementById("sim-console");
  const simPerspectiveWrap = document.getElementById("sim-perspective-wrap");
  const simScenarioBtns = Array.from(document.querySelectorAll("[data-scenario]"));
  const simInspectBtns = Array.from(document.querySelectorAll("[data-inspect]"));
  const simRouteBadge = document.getElementById("sim-route-badge");
  const simRiskPill = document.getElementById("sim-risk-pill");
  const simCmdText = document.getElementById("sim-cmd-text");
  const simTerminalOutput = document.getElementById("sim-terminal-output");
  const simSchemaLabel = document.getElementById("sim-schema-label");
  const simJsonOutput = document.getElementById("sim-json-output");
  const simVaultOutput = document.getElementById("sim-vault-output");
  const simReplayBtn = document.getElementById("sim-replay-btn");
  const simUndoBtn = document.getElementById("sim-undo-btn");
  const simCopyJsonBtn = document.getElementById("sim-copy-json");
  const simPanelTerminal = document.getElementById("sim-panel-terminal");
  const simPanelJson = document.getElementById("sim-panel-json");
  const simPanelVault = document.getElementById("sim-panel-vault");

  function clearReplayTimers() {
    replayTimers.forEach((id) => window.clearTimeout(id));
    replayTimers = [];
  }

  function renderTerminalLines(lines) {
    if (!simTerminalOutput) return;
    clearReplayTimers();
    simTerminalOutput.innerHTML = "";

    const appendLine = (item) => {
      const div = document.createElement("div");
      div.className = "sim-line";
      if (item.tone === "gold") div.classList.add("sim-line--gold");
      else if (item.tone === "muted") div.classList.add("sim-line--muted");
      else if (item.tone === "warn") div.classList.add("sim-line--warn");
      div.textContent = item.text;
      simTerminalOutput.appendChild(div);
    };

    if (isReducedMotion()) {
      lines.forEach(appendLine);
      return;
    }

    lines.forEach((item, idx) => {
      const t = window.setTimeout(() => appendLine(item), idx * 95);
      replayTimers.push(t);
    });
  }

  function renderScenario(key, showUndo) {
    const sc = SCENARIOS[key];
    if (!sc) return;
    activeScenarioKey = key;

    if (simRouteBadge) simRouteBadge.textContent = sc.route;
    if (simRiskPill) simRiskPill.textContent = sc.risk;
    if (simCmdText) simCmdText.textContent = sc.cmd;
    if (simSchemaLabel) simSchemaLabel.textContent = sc.schemaLabel;
    if (simJsonOutput) {
      const codeEl = simJsonOutput.querySelector("code") || simJsonOutput;
      codeEl.textContent = JSON.stringify(sc.json, null, 2);
    }
    if (simVaultOutput) {
      simVaultOutput.textContent = "";
      sc.vault.forEach((cell) => {
        const box = document.createElement("div");
        box.className = "vault-cell";

        const labelEl = document.createElement("span");
        labelEl.className = "vault-cell-label";
        labelEl.textContent = cell.label;

        const valEl = document.createElement("div");
        valEl.className = "vault-cell-val";
        valEl.textContent = cell.val;

        box.appendChild(labelEl);
        box.appendChild(valEl);
        simVaultOutput.appendChild(box);
      });
    }

    renderTerminalLines(showUndo ? sc.undoLines : sc.lines);
  }

  function setInspectTab(tabKey) {
    activeInspectKey = tabKey;
    simInspectBtns.forEach((btn) => {
      const active = btn.getAttribute("data-inspect") === tabKey;
      btn.classList.toggle("is-active", active);
      btn.setAttribute("aria-selected", active ? "true" : "false");
    });
    if (simPanelTerminal) simPanelTerminal.hidden = tabKey !== "terminal";
    if (simPanelJson) simPanelJson.hidden = tabKey !== "json";
    if (simPanelVault) simPanelVault.hidden = tabKey !== "vault";
  }

  simScenarioBtns.forEach((btn) => {
    btn.addEventListener("click", () => {
      const key = btn.getAttribute("data-scenario");
      if (!key || !SCENARIOS[key]) return;
      simScenarioBtns.forEach((b) => {
        const active = b === btn;
        b.classList.toggle("is-active", active);
        b.setAttribute("aria-selected", active ? "true" : "false");
      });
      renderScenario(key, false);
    });
  });

  simInspectBtns.forEach((btn) => {
    btn.addEventListener("click", () => {
      const key = btn.getAttribute("data-inspect");
      if (key) setInspectTab(key);
    });
  });

  if (simReplayBtn) {
    simReplayBtn.addEventListener("click", () => {
      setInspectTab("terminal");
      renderScenario(activeScenarioKey, false);
    });
  }

  if (simUndoBtn) {
    simUndoBtn.addEventListener("click", () => {
      setInspectTab("terminal");
      renderScenario(activeScenarioKey, true);
    });
  }

  if (simCopyJsonBtn && simJsonOutput) {
    simCopyJsonBtn.addEventListener("click", () => {
      copyText(simJsonOutput.textContent || "", "SIMULATOR JSON");
    });
  }

  // Subtle cursor-driven 3D perspective tilt (±2.5deg, desktop pointer only)
  if (simPerspectiveWrap && simConsole) {
    simPerspectiveWrap.addEventListener("pointermove", (ev) => {
      if (isReducedMotion() || coarsePointerQuery.matches) return;
      const rect = simPerspectiveWrap.getBoundingClientRect();
      if (!rect.width || !rect.height) return;
      const nx = (ev.clientX - rect.left) / rect.width - 0.5;
      const ny = (ev.clientY - rect.top) / rect.height - 0.5;
      const rotY = Math.max(-2.5, Math.min(2.5, nx * 5));
      const rotX = Math.max(-2.5, Math.min(2.5, -ny * 5));
      simConsole.style.setProperty("--tilt-x", `${rotX.toFixed(2)}deg`);
      simConsole.style.setProperty("--tilt-y", `${rotY.toFixed(2)}deg`);
    });

    simPerspectiveWrap.addEventListener("pointerleave", () => {
      simConsole.style.setProperty("--tilt-x", "0deg");
      simConsole.style.setProperty("--tilt-y", "0deg");
    });
  }

  renderScenario(activeScenarioKey, false);

  /* ------------------------------------------------------------------------
     Chapter 03 — 4-Layer Architecture, Risk Tiers, GBNF & SHA Copy
     ------------------------------------------------------------------------ */
  const ARCH_LAYERS = [
    {
      module: "CRATES/TSUGI-CORE/SRC/PROBE.RS",
      latency: "<10ms",
      title: "Vendored libgit2 State Fact Sheet",
      desc: "Directly queries Git object databases and index stages via git2 = \"0.21\" without fragile shell pipelines. Produces a bounded RepoState summary covering ongoing ops, unmerged stage blobs (:1:/:2:/:3:), branch divergence, worktrees, submodules, shallow clones, and large staged files.",
      bullets: [
        "Zero-LLM read-only snapshot used by both Tier-0 and escalated models.",
        "Extracts ancestor (:1:), ours (:2:), and theirs (:3:) hunks for 3-way merge reasoning.",
        "Feeds deterministic facts to prevent clean-tree hallucinations.",
      ],
    },
    {
      module: "CRATES/TSUGI-CORE/SRC/TIER0.RS + CONFLICT_FACTS.RS",
      latency: "<2ms",
      title: "80+ Canonical Fast-Path Rules & 11 Lockfiles",
      desc: "Pattern-matches 80+ deterministic Git scenarios in under 2ms with zero LLM invocation. Includes deterministic pre-resolution for Rule A1b (whitespace/blank-line one-sided no-ops relative to base), non-colliding import order, and 11 canonical lockfiles.",
      bullets: [
        "Supports Cargo.lock, package-lock.json, pnpm-lock.yaml, yarn.lock, bun.lock, bun.lockb, poetry.lock, Pipfile.lock, uv.lock, go.sum, Gemfile.lock.",
        "Handles detached HEADs, multi-remote ambiguity, shallow clones, and tier0_split partitioning.",
        "Executes immediately after binary install before downloading any AI model.",
      ],
    },
    {
      module: "CRATES/TSUGI-CORE/SRC/DAEMON.RS + ENGINE.RS + READ_TOOLS.RS",
      latency: "~0.4s",
      title: "CPU-Tuned Local Daemon, 5 GBNF Grammars & Hybrid Escalation",
      desc: "Auto-manages idle-timeout llama-server (b4800) with mmap, physical CPU thread tuning, q8_0 KV-cache quantization, cache_prompt reuse, and 300s idle shutdown. Enforces 5 GBNF grammars and 6 bounded read-only codebase tools, with optional OpenAiCompatible / Anthropic / Gemini escalation.",
      bullets: [
        "6 read-only tools: read_file, search_code, search_regex, list_files, git_show_commit, list_all_conflicts.",
        "Optional escalation loads TSUGI.md -> AGENTS.md -> CLAUDE.md and runs a bounded 2..=4 (default 3) verify/repair loop.",
        "API keys come solely from env vars (OPENAI_API_KEY, ANTHROPIC_API_KEY, GEMINI_API_KEY) and are redacted in output.",
      ],
    },
    {
      module: "CRATES/TSUGI-CORE/SRC/GUARDRAIL.RS + SAFETY_VAULT.RS + LEDGER.RS",
      latency: "ATOMIC",
      title: "Protected-Branch Locks, 3-Parent Snapshots & SQLite Ledger",
      desc: "Hard-blocks force-push and force-delete on main, master, and release/*, rewrites feature --force to --force-with-lease, and requires --yes --force-dangerous for dangerous/history-rewrite plans. Captures 3-parent snapshots under refs/tsugi/snapshots/ and local refs/heads/* tips.",
      bullets: [
        "Uses git config --get-regexp ^user\\.(name|email)$ directly so snapshots succeed even without global Git identity.",
        "tsugi guard install provides <15ms automatic pre-operation safety hooks.",
        "~/.tsugi/ledger.sqlite (rusqlite = \"0.40\") persists audit trails, snapshots, and REPL session_turns.",
      ],
    },
  ];

  const archBtns = Array.from(document.querySelectorAll("[data-layer]"));
  const archModule = document.getElementById("arch-detail-module");
  const archLatency = document.getElementById("arch-detail-latency");
  const archTitle = document.getElementById("arch-detail-title");
  const archDesc = document.getElementById("arch-detail-desc");
  const archBullets = document.getElementById("arch-detail-bullets");

  archBtns.forEach((btn) => {
    btn.addEventListener("click", () => {
      const idx = Number(btn.getAttribute("data-layer"));
      const item = ARCH_LAYERS[idx];
      if (!item) return;
      archBtns.forEach((b) => {
        const active = b === btn;
        b.classList.toggle("is-active", active);
        b.setAttribute("aria-selected", active ? "true" : "false");
      });
      if (archModule) archModule.textContent = item.module;
      if (archLatency) archLatency.textContent = item.latency;
      if (archTitle) archTitle.textContent = item.title;
      if (archDesc) archDesc.textContent = item.desc;
      if (archBullets) {
        archBullets.textContent = "";
        item.bullets.forEach((b) => {
          const li = document.createElement("li");
          li.textContent = b;
          archBullets.appendChild(li);
        });
      }
    });
  });

  const RISK_POLICIES = {
    READ_ONLY: {
      code: "TIER 01 · READ_ONLY",
      title: "Zero-mutation diagnostic inspection",
      desc: "Executes pure observation commands (status, log, rev-list, diff, reflog, cherry, for-each-ref, describe) without altering the index, working tree, or branch refs.",
      confirm: "None required",
      vault: "Read-only (no snapshot needed)",
      guard: "Shell injection & non-Git binary check active",
    },
    MUTATING_SAFE: {
      code: "TIER 02 · MUTATING_SAFE",
      title: "Reversible worktree & staging adjustments",
      desc: "Covers non-destructive operations such as git stash push, git switch -c, git fetch, git restore --staged, and clean branch merges.",
      confirm: "Prompted interactively; auto-confirmed with --yes",
      vault: "3-parent shadow snapshot pinned under refs/tsugi/snapshots/",
      guard: "Blocks non-Git commands in standard Git mode",
    },
    MUTATING_DANGEROUS: {
      code: "TIER 03 · MUTATING_DANGEROUS",
      title: "Working tree or index overwriting operations",
      desc: "Includes single-file git restore, git clean, and hard resets that overwrite local file buffers if unguarded.",
      confirm: "Interactive confirmation; requires BOTH --yes AND --force-dangerous",
      vault: "Full working tree + untracked + conflict metadata snapshot",
      guard: "Enforces repo-relative paths and pre-op SafetyVault commit",
    },
    HISTORY_REWRITE: {
      code: "TIER 04 · HISTORY_REWRITE",
      title: "Commit graph & ref history modifications",
      desc: "Applies to rebase, amend, git reset --soft, and lease-checked pushes. Protected branches (main, master, release/*) are hard-locked by default.",
      confirm: "Explicit confirmation + --yes --force-dangerous required for auto-confirm",
      vault: "Pins all refs/heads/* branch tips + HEAD + detached ref state",
      guard: "Blocks protected-branch force-push; rewrites --force to --force-with-lease",
    },
  };

  const riskTabs = Array.from(document.querySelectorAll("[data-risk]"));
  const riskCode = document.getElementById("risk-tier-code");
  const riskTitle = document.getElementById("risk-panel-title");
  const riskDesc = document.getElementById("risk-panel-desc");
  const riskConfirm = document.getElementById("risk-confirm");
  const riskVault = document.getElementById("risk-vault");
  const riskGuard = document.getElementById("risk-guard");

  riskTabs.forEach((btn) => {
    btn.addEventListener("click", () => {
      const key = btn.getAttribute("data-risk");
      const item = RISK_POLICIES[key];
      if (!item) return;
      riskTabs.forEach((t) => {
        const active = t === btn;
        t.classList.toggle("is-active", active);
        t.setAttribute("aria-selected", active ? "true" : "false");
      });
      if (riskCode) riskCode.textContent = item.code;
      if (riskTitle) riskTitle.textContent = item.title;
      if (riskDesc) riskDesc.textContent = item.desc;
      if (riskConfirm) riskConfirm.textContent = item.confirm;
      if (riskVault) riskVault.textContent = item.vault;
      if (riskGuard) riskGuard.textContent = item.guard;
    });
  });

  const copyGbnfBtn = document.getElementById("copy-gbnf");
  const gbnfCodeEl = document.getElementById("gbnf-code");
  if (copyGbnfBtn && gbnfCodeEl) {
    copyGbnfBtn.addEventListener("click", () => copyText(gbnfCodeEl.textContent || "", "TSUGI_PLAN.GBNF"));
  }

  document.querySelectorAll("[data-copy-sha]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const sha = btn.getAttribute("data-copy-sha") || "";
      copyText(sha, "SHA-256 DIGEST");
    });
  });

  /* ------------------------------------------------------------------------
     Chapter 05 — Filterable CLI Command Grid
     ------------------------------------------------------------------------ */
  const COMMANDS = [
    { cmd: "tsugi", cat: "core", desc: "Launch interactive conversational Git REPL session (persisted session_turns in SQLite)." },
    { cmd: "tsugi chat", cat: "core", desc: "Explicitly start the interactive Git co-pilot session with slash commands." },
    { cmd: "tsugi fix [intent]", cat: "core", desc: "Diagnose and repair repository state (auto-detects when intent is omitted)." },
    { cmd: "tsugi diagnose", cat: "core", desc: "Read-only dry-run state report and recommended plan with zero mutations." },
    { cmd: "tsugi explain <cmd>", cat: "core", desc: "Explain any Git command or strategy in plain English (Tier-0 static + local SLM)." },
    { cmd: "tsugi split [--dry-run]", cat: "hygiene", desc: "Partition dirty working tree changes into atomic Conventional Commits." },
    { cmd: "tsugi pr-ready [--base]", cat: "hygiene", desc: "Audit branch for Conventional Commits, linear history, and added-line secrets." },
    { cmd: "tsugi log [--limit 30] [--analyze]", cat: "hygiene", desc: "Inspect commit history with Conventional Commit and graph metrics." },
    { cmd: "tsugi undo", cat: "safety", desc: "Atomically restore pre-fix HEAD, branches, index, and untracked files from SafetyVault." },
    { cmd: "tsugi history [--limit 10]", cat: "safety", desc: "Inspect past Tsugi operations and snapshot IDs recorded in ledger.sqlite." },
    { cmd: "tsugi recover [--limit 10]", cat: "safety", desc: "Search lost, deleted, or dangling commits via reflog and git fsck." },
    { cmd: "tsugi guard install|uninstall|status", cat: "safety", desc: "Manage <15ms pre-operation safety hooks (.git/hooks or global core.hooksPath)." },
    { cmd: "tsugi cleanup [--days 30]", cat: "safety", desc: "Prune expired SafetyVault snapshot refs older than N days." },
    { cmd: "tsugi setup", cat: "config", desc: "Zero-touch setup: downloads llama-server (b4800) and SHA-256-verified GGUF weights." },
    { cmd: "tsugi status", cat: "config", desc: "Check local binary, model checksum, daemon health, and hardware readiness." },
    { cmd: "tsugi config show|set-escalation|clear-escalation|test", cat: "config", desc: "Inspect or configure hybrid escalation endpoints (env-var API keys only)." },
    { cmd: "tsugi daemon status|stop", cat: "config", desc: "Inspect PID/port (8089) or stop the auto-managed idle-timeout llama-server daemon." },
    { cmd: "tsugi init <powershell|bash|zsh|fish>", cat: "config", desc: "Emit shell integration hook that hints tsugi whenever a git command fails." },
  ];

  const cmdGrid = document.getElementById("cmd-grid");
  const cmdFilterBtns = Array.from(document.querySelectorAll("[data-cmd-filter]"));

  function renderCommands(filterKey) {
    if (!cmdGrid) return;
    const list = filterKey === "all" ? COMMANDS : COMMANDS.filter((c) => c.cat === filterKey);
    cmdGrid.textContent = "";
    list.forEach((item) => {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "cmd-card";

      const head = document.createElement("div");
      head.className = "cmd-card-head";

      const code = document.createElement("code");
      code.textContent = item.cmd;

      const cat = document.createElement("span");
      cat.className = "cmd-cat";
      cat.textContent = item.cat;

      head.appendChild(code);
      head.appendChild(cat);

      const desc = document.createElement("p");
      desc.textContent = item.desc;

      btn.appendChild(head);
      btn.appendChild(desc);
      btn.addEventListener("click", () => copyText(item.cmd, item.cmd));
      cmdGrid.appendChild(btn);
    });
  }

  cmdFilterBtns.forEach((btn) => {
    btn.addEventListener("click", () => {
      const key = btn.getAttribute("data-cmd-filter") || "all";
      cmdFilterBtns.forEach((b) => {
        const active = b === btn;
        b.classList.toggle("is-active", active);
        b.setAttribute("aria-selected", active ? "true" : "false");
      });
      renderCommands(key);
    });
  });

  renderCommands("all");
  updateScrollChoreography();
})();
