#!/usr/bin/env node
// Deterministic GitHub Issue tracker helper for agent skills.
// Requires Node.js 18+ and authenticated `gh` CLI (or GH_TOKEN / GITHUB_TOKEN).
// Pure English output to satisfy pengj-templates bidirectional i18n audit.

import { execFileSync } from "node:child_process";
import { pathToFileURL } from "node:url";

export const MANAGED_LABELS = [
  { name: "spec", color: "5319e7", description: "Parent specification issue" },
  { name: "ticket:feat", color: "0e8a16", description: "Implementation ticket: new feature" },
  { name: "ticket:fix", color: "d93f0b", description: "Implementation ticket: bug fix" },
  { name: "ticket:refactor", color: "1d76db", description: "Implementation ticket: refactoring" },
  { name: "ticket:test", color: "006b75", description: "Implementation ticket: testing and verification" },
  { name: "ticket:docs", color: "0075ca", description: "Implementation ticket: documentation and ADR" },
  { name: "ticket:chore", color: "cfd3d7", description: "Implementation ticket: build, CI, or maintenance" },
  { name: "wayfinder:map", color: "5319e7", description: "Wayfinder decision map" },
  { name: "wayfinder:research", color: "0075ca", description: "Wayfinder research ticket" },
  { name: "wayfinder:prototype", color: "fbca04", description: "Wayfinder prototype ticket" },
  { name: "wayfinder:grilling", color: "d876e3", description: "Wayfinder grilling ticket" },
  { name: "wayfinder:task", color: "0e8a16", description: "Wayfinder prerequisite task" },
  { name: "bug", color: "d73a4a", description: "Standalone bug report" },
  { name: "ready-for-human", color: "fbca04", description: "Requires human implementation or decision" },
  { name: "needs-info", color: "d876e3", description: "Waiting for more information" },
  { name: "needs-triage", color: "ededed", description: "Needs maintainer triage" },
];

export const PRIMARY_MANAGED_LABELS = new Set([
  "spec",
  "ticket:feat",
  "ticket:fix",
  "ticket:refactor",
  "ticket:test",
  "ticket:docs",
  "ticket:chore",
  "bug",
  "wayfinder:map",
  "wayfinder:research",
  "wayfinder:prototype",
  "wayfinder:grilling",
  "wayfinder:task",
]);

export const DEPRECATED_LABELS = new Set([
  "enhancement",
  "documentation",
  "duplicate",
  "invalid",
  "question",
  "good first issue",
  "help wanted",
  "accessibility",
  "wontfix",
  "ready-for-agent",
]);

const SCOPE_PATTERN = "[a-z0-9][a-z0-9,._/-]*";
const INTERNAL_QUESTION_RE = /\bQ\d+\b/i;
export const ASSIGNEE_REQUIRED_STATUSES = new Set(["in progress", "in review", "done"]);

export function validateIssueRecord(issue, options = {}) {
  const violations = [];
  const title = typeof issue?.title === "string" ? issue.title.trim() : "";
  const body = typeof issue?.body === "string" ? issue.body.trim() : "";
  const labels = (issue?.labels || [])
    .map((l) => (typeof l === "string" ? l : l?.name))
    .filter(Boolean);
  const lowerLabels = labels.map((l) => l.toLowerCase());
  const status =
    typeof issue?.status === "string"
      ? issue.status.trim()
      : typeof issue?.status?.name === "string"
        ? issue.status.name.trim()
        : "";

  if (!body) {
    violations.push("Issue body must not be empty");
  }

  for (const label of labels) {
    if (DEPRECATED_LABELS.has(label.toLowerCase())) {
      violations.push(`Deprecated noise label present: ${label}`);
    }
  }

  const primaryLabels = lowerLabels.filter((l) => PRIMARY_MANAGED_LABELS.has(l));
  if (primaryLabels.length === 0) {
    violations.push(
      "Missing primary managed label (expected spec, ticket:<type>, bug, or wayfinder:*)"
    );
  }

  if (!title) {
    violations.push("Issue title must not be empty");
  } else {
    if (INTERNAL_QUESTION_RE.test(title)) {
      violations.push("Title must not contain internal grilling question numbers (e.g., Q1, Q2)");
    }

    const ticketLabel = primaryLabels.find((l) => l.startsWith("ticket:"));
    const hasSpec = primaryLabels.includes("spec");
    const hasBug = primaryLabels.includes("bug");

    if (hasSpec) {
      const specRe = new RegExp(`^spec\\(${SCOPE_PATTERN}\\):\\s+\\S`);
      if (!specRe.test(title)) {
        violations.push('Title must match "spec(<scope>): <concise title>" for spec issues');
      }
    } else if (ticketLabel) {
      const type = ticketLabel.slice("ticket:".length);
      const indexPart = options.requireSubTicketIndex ? "\\[\\d+\\/\\d+\\]\\s+" : "(?:\\[\\d+\\/\\d+\\]\\s+)?";
      const ticketRe = new RegExp(`^${type}\\(${SCOPE_PATTERN}\\):\\s+${indexPart}\\S`);
      if (!ticketRe.test(title)) {
        const fmt = options.requireSubTicketIndex
          ? `${type}(<scope>): [i/N] <concise title>`
          : `${type}(<scope>): <concise title> (or with [i/N])`;
        violations.push(`Title must match "${fmt}" for ${ticketLabel} issues`);
      }
    } else if (hasBug) {
      const bugRe = new RegExp(`^(?:fix|bug)\\(${SCOPE_PATTERN}\\):\\s+\\S`);
      if (!bugRe.test(title)) {
        violations.push('Title must match "fix(<scope>): <concise title>" for bug issues');
      }
    }
  }

  const assignees = (issue?.assignees || [])
    .map((a) => (typeof a === "string" ? a.trim() : a?.login?.trim()))
    .filter(Boolean);

  if (!status) {
    violations.push("Native Issue Status must be set (Backlog, Todo, In progress, In review, or Done)");
  } else {
    if (
      options.expectStatus &&
      status.toLowerCase() !== String(options.expectStatus).trim().toLowerCase()
    ) {
      violations.push(
        `Native Issue Status is "${status}", expected "${options.expectStatus}"`
      );
    }
    if (ASSIGNEE_REQUIRED_STATUSES.has(status.toLowerCase()) && assignees.length === 0) {
      const issueHint = issue?.number ? ` --issue ${issue.number}` : " --issue <N>";
      violations.push(
        `Issue with status "${status}" must have at least one assignee (run: node .agents/skills/setup-matt-pocock-skills/scripts/gh-issue-ops.mjs assign-issue${issueHint} --assignee @me)`
      );
    }
  }

  return {
    ok: violations.length === 0,
    violations,
  };
}

function runGh(args, allowFailure = false) {
  try {
    return execFileSync("gh", args, {
      encoding: "utf8",
      stdio: ["ignore", "pipe", "pipe"],
    }).trim();
  } catch (err) {
    if (allowFailure) {
      return null;
    }
    const stderr = (err.stderr || "").toString().trim();
    const stdout = (err.stdout || "").toString().trim();
    throw new Error(`gh ${args.join(" ")} failed: ${stderr || stdout || err.message}`);
  }
}

function ghJson(args) {
  const out = runGh(args);
  return out ? JSON.parse(out) : null;
}

function resolveRepo(repoArg) {
  if (repoArg) {
    return repoArg;
  }
  const out = runGh(["repo", "view", "--json", "nameWithOwner", "--jq", ".nameWithOwner"]);
  if (!out || !out.includes("/")) {
    throw new Error("Unable to resolve owner/repo; pass --repo owner/repo explicitly.");
  }
  return out;
}

function parseArgs(argv) {
  const cmd = argv[2];
  const flags = {};
  for (let i = 3; i < argv.length; i++) {
    const token = argv[i];
    if (token.startsWith("--")) {
      const key = token.slice(2);
      const next = argv[i + 1];
      if (!next || next.startsWith("--")) {
        flags[key] = true;
      } else {
        flags[key] = next;
        i++;
      }
    }
  }
  return { cmd, flags };
}

function parseNumberList(raw, flagName) {
  if (!raw) {
    throw new Error(`Missing required flag --${flagName}`);
  }
  return String(raw)
    .split(",")
    .map((s) => Number(s.trim().replace(/^#/, "")))
    .filter((n) => Number.isInteger(n) && n > 0);
}

function fetchNativeStatus(repo, issueNum) {
  const [owner, name] = repo.split("/");
  const query = `query($owner:String!,$name:String!,$num:Int!){repository(owner:$owner,name:$name){issue(number:$num){status{name}}}}`;
  const resp = ghJson([
    "api",
    "graphql",
    "-f",
    `query=${query}`,
    "-f",
    `owner=${owner}`,
    "-f",
    `name=${name}`,
    "-F",
    `num=${issueNum}`,
  ]);
  return resp?.data?.repository?.issue?.status?.name || null;
}

function syncLabels(repo, pruneDefaults) {
  const existing = ghJson(["api", "--paginate", `repos/${repo}/labels?per_page=100`]) || [];
  const existingMap = new Map(existing.map((l) => [l.name.toLowerCase(), l]));
  const created = [];
  const updated = [];
  const deleted = [];

  for (const spec of MANAGED_LABELS) {
    const cur = existingMap.get(spec.name.toLowerCase());
    if (!cur) {
      runGh([
        "api",
        "--method",
        "POST",
        `repos/${repo}/labels`,
        "-f",
        `name=${spec.name}`,
        "-f",
        `color=${spec.color}`,
        "-f",
        `description=${spec.description}`,
      ]);
      created.push(spec.name);
    } else if (
      cur.color.toLowerCase() !== spec.color.toLowerCase() ||
      (cur.description || "") !== spec.description
    ) {
      runGh([
        "api",
        "--method",
        "PATCH",
        `repos/${repo}/labels/${encodeURIComponent(cur.name)}`,
        "-f",
        `new_name=${spec.name}`,
        "-f",
        `color=${spec.color}`,
        "-f",
        `description=${spec.description}`,
      ]);
      updated.push(spec.name);
    }
  }

  if (pruneDefaults) {
    for (const cur of existing) {
      const lower = cur.name.toLowerCase();
      if (lower.startsWith("autorelease:")) {
        continue;
      }
      if (DEPRECATED_LABELS.has(lower)) {
        runGh(["api", "--method", "DELETE", `repos/${repo}/labels/${encodeURIComponent(cur.name)}`]);
        deleted.push(cur.name);
      }
    }
  }

  console.log(JSON.stringify({ repo, created, updated, deleted }, null, 2));
}

function ensureLabelsOnIssue(repo, issueNum, labelList) {
  const existing = ghJson(["api", "--paginate", `repos/${repo}/labels?per_page=100`]) || [];
  const existingNames = new Set(existing.map((l) => l.name.toLowerCase()));
  const managedMap = new Map(MANAGED_LABELS.map((l) => [l.name.toLowerCase(), l]));

  for (const name of labelList) {
    if (!existingNames.has(name.toLowerCase())) {
      const def = managedMap.get(name.toLowerCase()) || {
        name,
        color: "ededed",
        description: "",
      };
      runGh([
        "api",
        "--method",
        "POST",
        `repos/${repo}/labels`,
        "-f",
        `name=${def.name}`,
        "-f",
        `color=${def.color}`,
        "-f",
        `description=${def.description}`,
      ]);
      existingNames.add(name.toLowerCase());
    }
  }

  const args = ["api", "--method", "POST", `repos/${repo}/issues/${issueNum}/labels`];
  for (const name of labelList) {
    args.push("-f", `labels[]=${name}`);
  }
  runGh(args);
  console.log(JSON.stringify({ repo, issue: issueNum, labels_added: labelList }, null, 2));
}

function linkSubIssue(repo, parentNum, childNum) {
  const child = ghJson(["api", `repos/${repo}/issues/${childNum}`]);
  if (!child || !child.id) {
    throw new Error(`Could not resolve numeric database id for issue #${childNum}`);
  }
  const expectedParentSuffix = `/issues/${parentNum}`;
  if (child.parent_issue_url && child.parent_issue_url.endsWith(expectedParentSuffix)) {
    console.log(JSON.stringify({ repo, parent: parentNum, child: childNum, status: "already_linked" }));
    return;
  }

  runGh([
    "api",
    "--method",
    "POST",
    `repos/${repo}/issues/${parentNum}/sub_issues`,
    "-F",
    `sub_issue_id=${child.id}`,
  ]);

  // Read-back verification (never silently degrade).
  const verified = ghJson(["api", `repos/${repo}/issues/${childNum}`]);
  if (!verified.parent_issue_url || !verified.parent_issue_url.endsWith(expectedParentSuffix)) {
    throw new Error(
      `Verification failed: issue #${childNum} parent_issue_url is ${verified.parent_issue_url || "null"}, expected #${parentNum}`
    );
  }
  console.log(JSON.stringify({ repo, parent: parentNum, child: childNum, status: "linked_and_verified" }));
}

function linkBlockedBy(repo, childNum, blockerNums) {
  const linked = [];
  for (const blockerNum of blockerNums) {
    const blocker = ghJson(["api", `repos/${repo}/issues/${blockerNum}`]);
    if (!blocker || !blocker.id) {
      throw new Error(`Could not resolve numeric database id for blocker #${blockerNum}`);
    }
    try {
      runGh([
        "api",
        "--method",
        "POST",
        `repos/${repo}/issues/${childNum}/dependencies/blocked_by`,
        "-F",
        `issue_id=${blocker.id}`,
      ]);
    } catch (err) {
      // Idempotent if already linked (HTTP 422 duplicate).
      if (!String(err.message).includes("already") && !String(err.message).includes("422")) {
        throw err;
      }
    }
    linked.push(blockerNum);
  }

  // Read-back verification via GraphQL blockedBy list.
  const [owner, name] = repo.split("/");
  const query = `query($owner:String!,$name:String!,$num:Int!){repository(owner:$owner,name:$name){issue(number:$num){blockedBy(first:50){nodes{number}}}}}`;
  const resp = ghJson([
    "api",
    "graphql",
    "-f",
    `query=${query}`,
    "-f",
    `owner=${owner}`,
    "-f",
    `name=${name}`,
    "-F",
    `num=${childNum}`,
  ]);
  const actual = new Set((resp?.data?.repository?.issue?.blockedBy?.nodes || []).map((n) => n.number));
  const missing = blockerNums.filter((b) => !actual.has(b));
  if (missing.length > 0) {
    throw new Error(`Verification failed: issue #${childNum} is missing native blocked_by links: ${missing.join(", ")}`);
  }
  console.log(JSON.stringify({ repo, child: childNum, blocked_by: linked, status: "linked_and_verified" }));
}

function assignIssue(repo, issueNums, assignee = "@me") {
  const results = [];
  for (const num of issueNums) {
    runGh(["issue", "edit", String(num), "--repo", repo, "--add-assignee", assignee]);
    const verified = ghJson(["api", `repos/${repo}/issues/${num}`]);
    const assignees = (verified?.assignees || []).map((a) => a.login).filter(Boolean);
    if (assignees.length === 0) {
      throw new Error(`Verification failed: issue #${num} still has no assignees after adding "${assignee}"`);
    }
    results.push({ issue: num, assignees });
  }
  console.log(JSON.stringify({ repo, assigned: results }, null, 2));
}

function setStatus(repo, issueNums, targetStatus) {
  const [owner, name] = repo.split("/");
  const statusQuery = `query($owner:String!,$name:String!){repository(owner:$owner,name:$name){planningStatuses(first:20){nodes{id name}}}}`;
  const statusResp = ghJson([
    "api",
    "graphql",
    "-f",
    `query=${statusQuery}`,
    "-f",
    `owner=${owner}`,
    "-f",
    `name=${name}`,
  ]);
  const statuses = statusResp?.data?.repository?.planningStatuses?.nodes || [];
  const matched = statuses.find((s) => s.name.toLowerCase() === targetStatus.toLowerCase());
  if (!matched) {
    throw new Error(
      `Status "${targetStatus}" not found in ${repo}. Available: ${statuses.map((s) => s.name).join(", ")}`
    );
  }

  const results = [];
  for (const num of issueNums) {
    const issueQuery = `query($owner:String!,$name:String!,$num:Int!){repository(owner:$owner,name:$name){issue(number:$num){id assignees(first:5){nodes{login}}}}}`;
    const issueResp = ghJson([
      "api",
      "graphql",
      "-f",
      `query=${issueQuery}`,
      "-f",
      `owner=${owner}`,
      "-f",
      `name=${name}`,
      "-F",
      `num=${num}`,
    ]);
    const issueNode = issueResp?.data?.repository?.issue;
    const issueId = issueNode?.id;
    if (!issueId) {
      throw new Error(`Issue #${num} not found in ${repo}`);
    }
    const existingAssignees = (issueNode?.assignees?.nodes || []).map((a) => a.login).filter(Boolean);
    const mut = `mutation($id:ID!,$statusId:ID!){updateIssue(input:{id:$id,statusId:$statusId}){issue{number status{name}}}}`;
    const mutResp = ghJson([
      "api",
      "graphql",
      "-f",
      `query=${mut}`,
      "-f",
      `id=${issueId}`,
      "-f",
      `statusId=${matched.id}`,
    ]);
    const finalName = mutResp?.data?.updateIssue?.issue?.status?.name;
    if (!finalName || finalName.toLowerCase() !== matched.name.toLowerCase()) {
      throw new Error(`Verification failed: issue #${num} status is "${finalName}", expected "${matched.name}"`);
    }
    let autoAssigned = false;
    if (ASSIGNEE_REQUIRED_STATUSES.has(finalName.toLowerCase()) && existingAssignees.length === 0) {
      runGh(["issue", "edit", String(num), "--repo", repo, "--add-assignee", "@me"]);
      autoAssigned = true;
    }
    results.push({ issue: num, status: finalName, auto_assigned: autoAssigned });
  }
  console.log(JSON.stringify({ repo, updated: results }, null, 2));
}

function verifyIssue(repo, issueNum, expectStatus) {
  const issue = ghJson(["api", `repos/${repo}/issues/${issueNum}`]);
  const status = issue.status?.name || fetchNativeStatus(repo, issueNum);
  const assignees = (issue.assignees || []).map((a) => a.login).filter(Boolean);
  const check = validateIssueRecord(
    {
      number: issue.number,
      title: issue.title,
      body: issue.body,
      labels: issue.labels,
      assignees,
      status,
    },
    { expectStatus }
  );
  const report = {
    repo,
    ok: check.ok,
    issue: {
      number: issue.number,
      title: issue.title,
      state: issue.state,
      status,
      assignees,
      labels: (issue.labels || []).map((l) => l.name),
    },
    violations: check.violations,
  };
  console.log(JSON.stringify(report, null, 2));
  if (!check.ok) {
    process.exit(1);
  }
}

function verifySpec(repo, specNum) {
  const spec = ghJson(["api", `repos/${repo}/issues/${specNum}`]);
  const specStatus = spec.status?.name || fetchNativeStatus(repo, specNum);
  const specAssignees = (spec.assignees || []).map((a) => a.login).filter(Boolean);
  const specCheck = validateIssueRecord({
    number: spec.number,
    title: spec.title,
    body: spec.body,
    labels: spec.labels,
    assignees: specAssignees,
    status: specStatus,
  });

  const subs = ghJson(["api", "--paginate", `repos/${repo}/issues/${specNum}/sub_issues?per_page=100`]) || [];
  let allOk = specCheck.ok;
  const tickets = subs.map((t) => {
    const tStatus = t.status?.name || fetchNativeStatus(repo, t.number);
    const tAssignees = (t.assignees || []).map((a) => a.login).filter(Boolean);
    const tCheck = validateIssueRecord({
      number: t.number,
      title: t.title,
      body: t.body,
      labels: t.labels,
      assignees: tAssignees,
      status: tStatus,
    });
    if (!tCheck.ok) {
      allOk = false;
    }
    return {
      number: t.number,
      title: t.title,
      state: t.state,
      status: tStatus,
      assignees: tAssignees,
      labels: (t.labels || []).map((l) => l.name),
      blocked_by_open: t.issue_dependencies_summary?.blocked_by || 0,
      blocked_by_total: t.issue_dependencies_summary?.total_blocked_by || 0,
      ok: tCheck.ok,
      violations: tCheck.violations,
    };
  });

  const report = {
    repo,
    ok: allOk,
    spec: {
      number: spec.number,
      title: spec.title,
      state: spec.state,
      status: specStatus,
      assignees: specAssignees,
      labels: (spec.labels || []).map((l) => l.name),
      sub_issues_total: spec.sub_issues_summary?.total || 0,
      ok: specCheck.ok,
      violations: specCheck.violations,
    },
    tickets,
  };
  console.log(JSON.stringify(report, null, 2));
  if (!allOk) {
    process.exit(1);
  }
}

function main() {
  const { cmd, flags } = parseArgs(process.argv);
  if (!cmd || cmd === "--help" || cmd === "-h" || flags.help) {
    console.log(
      [
        "Usage: node gh-issue-ops.mjs <command> [options]",
        "Commands:",
        "  sync-labels      [--repo owner/repo] [--prune-defaults]",
        "  ensure-labels    --issue <N> --labels <a,b> [--repo owner/repo]",
        "  link-sub-issue   --parent <N> --child <M> [--repo owner/repo]",
        "  link-blocked-by  --child <M> --blocker <B1,B2> [--repo owner/repo]",
        "  assign-issue     --issue <N1,N2> [--assignee @me] [--repo owner/repo]",
        "  set-status       --issue <N1,N2> --status <Backlog|Todo|In progress|In review|Done> [--repo owner/repo]",
        "  verify-issue     --issue <N> [--expect-status <Status>] [--repo owner/repo]",
        "  verify-spec      --spec <N> [--repo owner/repo]",
      ].join("\n")
    );
    return;
  }

  const repo = resolveRepo(flags.repo);
  switch (cmd) {
    case "sync-labels":
      syncLabels(repo, Boolean(flags["prune-defaults"]));
      break;
    case "ensure-labels": {
      const [issueNum] = parseNumberList(flags.issue, "issue");
      const labels = String(flags.labels || "")
        .split(",")
        .map((s) => s.trim())
        .filter(Boolean);
      if (labels.length === 0) throw new Error("Missing required flag --labels");
      ensureLabelsOnIssue(repo, issueNum, labels);
      break;
    }
    case "link-sub-issue": {
      const [parentNum] = parseNumberList(flags.parent, "parent");
      const [childNum] = parseNumberList(flags.child, "child");
      linkSubIssue(repo, parentNum, childNum);
      break;
    }
    case "link-blocked-by": {
      const [childNum] = parseNumberList(flags.child, "child");
      const blockers = parseNumberList(flags.blocker, "blocker");
      linkBlockedBy(repo, childNum, blockers);
      break;
    }
    case "assign-issue": {
      const issues = parseNumberList(flags.issue, "issue");
      const assignee =
        typeof flags.assignee === "string" && flags.assignee.trim() ? flags.assignee.trim() : "@me";
      assignIssue(repo, issues, assignee);
      break;
    }
    case "set-status": {
      const issues = parseNumberList(flags.issue, "issue");
      if (!flags.status) throw new Error("Missing required flag --status");
      setStatus(repo, issues, String(flags.status));
      break;
    }
    case "verify-issue": {
      const [issueNum] = parseNumberList(flags.issue, "issue");
      const expectStatus = typeof flags["expect-status"] === "string" ? flags["expect-status"] : undefined;
      verifyIssue(repo, issueNum, expectStatus);
      break;
    }
    case "verify-spec": {
      const [specNum] = parseNumberList(flags.spec, "spec");
      verifySpec(repo, specNum);
      break;
    }
    default:
      throw new Error(`Unknown command: ${cmd}`);
  }
}

const isDirectEntry =
  process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href;

if (isDirectEntry) {
  try {
    main();
  } catch (err) {
    console.error(err.message || err);
    process.exit(1);
  }
}