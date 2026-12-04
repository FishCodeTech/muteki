import type { StudioReport, ReportTemplateId, ReadinessLevel } from "../model";

type Api = Record<string, unknown>;
const text = (v: unknown) => (typeof v === "string" ? v : "");
const num = (v: unknown, d = 0) => (Number.isFinite(Number(v)) ? Number(v) : d);
const iso = (v: unknown) => text(v) || "";

const TEMPLATE_ALIASES: Record<string, ReportTemplateId> = {
  "generic-zh-v1": "general_src",
  generic: "general_src",
  general_src: "general_src",
  "enterprise-src-v1": "bsrc",
  enterprise_src: "bsrc",
  bsrc: "bsrc",
  "edusrc-v1": "edusrc",
  edusrc: "edusrc",
  "butian-v1": "butian",
  butian: "butian",
  "hackerone-en-v1": "hackerone-en-v1",
  "bugcrowd-en-v1": "bugcrowd-en-v1",
  "bilingual-src-v1": "bilingual-src-v1",
};

export function normalizeTemplateId(raw: unknown): ReportTemplateId {
  const value = typeof raw === "string" ? raw.trim() : text((raw as Api | undefined)?.id).trim();
  return TEMPLATE_ALIASES[value] ?? ((value || "general_src") as ReportTemplateId);
}

function stripStepPrefix(step: string): string {
  return step.trim().replace(/^\d+[).、）]\s*/, "").trim();
}

export function normalizeSteps(raw: unknown): string[] {
  if (Array.isArray(raw)) {
    return raw
      .map((step) => stripStepPrefix(typeof step === "string" ? step : text((step as Api)?.action) || text((step as Api)?.step) || text((step as Api)?.text)))
      .filter(Boolean);
  }
  if (typeof raw !== "string" || !raw.trim()) return [];
  const trimmed = raw.trim();
  const lines = trimmed.split(/\r?\n/).map(stripStepPrefix).filter(Boolean);
  if (lines.length > 1) return lines;
  const inline = trimmed.split(/\s+(?=\d+[).、）]\s*)/).map(stripStepPrefix).filter(Boolean);
  return inline.length ? inline : [stripStepPrefix(trimmed)];
}

export function parseCvssFromText(raw: string): { vector: string; score: number } {
  const vectorMatch = /CVSS:3\.[01]\/[A-Za-z0-9:/._-]+/.exec(raw);
  const vector = vectorMatch ? vectorMatch[0] : "";
  const remainder = vector ? raw.replace(vector, " ") : raw;
  const scoreMatch = /([0-9]+(?:\.[0-9]+)?)/.exec(remainder);
  const parsed = scoreMatch ? Number(scoreMatch[1]) : 0;
  return {
    vector,
    score: Number.isFinite(parsed) && parsed >= 0 && parsed <= 10 ? parsed : 0,
  };
}

export function docSections(doc: Api, topLevel?: Api): StudioReport["sections"] {
  const steps = normalizeSteps(doc.steps ?? doc.reproduction_steps);
  const docCvss = (doc.cvss && typeof doc.cvss === "object" ? doc.cvss : {}) as Api;
  const topCvss = (topLevel?.cvss && typeof topLevel.cvss === "object" ? topLevel.cvss : {}) as Api;
  const cvssText = typeof doc.cvss === "string" ? doc.cvss : typeof topLevel?.cvss === "string" ? topLevel.cvss : "";
  const parsedCvss = cvssText ? parseCvssFromText(cvssText) : { vector: "", score: 0 };
  const limitations = text(doc.limitations);
  const restoration = text(doc.restoration);
  const mergedLimitations = limitations && restoration && !limitations.includes(restoration)
    ? `${limitations}\n\n环境恢复：${restoration}`
    : limitations || restoration;
  return {
    scopeAndTarget: text(doc.scope_and_target) || text(doc.scope) || text(doc.target) || text(topLevel?.target),
    preconditions: text(doc.preconditions) || text(doc.attacker) || "",
    mechanism: text(doc.mechanism) || text(doc.overview),
    normalVsActual: text(doc.normal_vs_actual) || [text(doc.normal_behavior), text(doc.actual_behavior)].filter(Boolean).join("\n\n"),
    steps,
    pocScript: text(doc.poc_script) || text(doc.poc) || "",
    pocVerified: doc.poc_verified === true,
    confirmedImpact: text(doc.confirmed_impact) || text(doc.impact) || "",
    conditionalImpact: text(doc.conditional_impact) || "",
    counterEvidence: text(doc.counterevidence) || text(doc.counter_evidence) || text(doc.counterEvidence) || "",
    cvssVector: text(doc.cvss_vector) || text(docCvss.vector) || text(topCvss.vector) || parsedCvss.vector,
    cvssScore: num(doc.cvss_score ?? docCvss.score ?? topCvss.score ?? parsedCvss.score),
    remediation: text(doc.remediation) || "",
    limitations: mergedLimitations,
  };
}

export function draftToReport(row: Api, projectId: string): StudioReport {
  const docFallback = (row.document && typeof row.document === "object" ? row.document : {}) as Api;
  const rawSections = (row.sections && typeof row.sections === "object" ? row.sections : {}) as Api;
  const mergedSections = { ...docFallback, ...rawSections };
  return {
    id: text(row.draft_id), projectId, findingId: text(row.finding_id),
    title: text(row.title) || text(docFallback.title) || "未命名草稿",
    target: text(row.target) || text(docFallback.target),
    evidenceExchangeId: text(row.evidence_exchange_id),
    draftSummary: text(row.summary),
    draftReviewNote: text(row.review_note),
    version: num(row.version) || 1, status: "draft",
    supersedesReportId: text(row.base_report_id) || text(row.supersedes) || undefined,
    templateId: normalizeTemplateId(row.template_id ?? row.template),
    createdAt: iso(row.created_at) || iso(row.updated_at), updatedAt: iso(row.updated_at),
    targetVersion: text(row.target_version) || text(docFallback.target_version) || "",
    scopeRef: text(row.scope_ref), planRef: text(row.plan_ref),
    readiness: (text(row.readiness) || "RED") as ReadinessLevel,
    sections: docSections(mergedSections, row),
    evidenceIds: (row.evidence_ids as string[]) ?? [],
    materialGaps: (row.material_gaps as string[]) ?? [],
    strangerChecklist: [],
    submission: { status: "not_submitted", externalTicketId: "", platformName: "", rewardStatus: "none", rewardCurrency: "CNY", notes: "", auditTrail: [] },
    _revision: num(row.revision),
  } as unknown as StudioReport;
}
