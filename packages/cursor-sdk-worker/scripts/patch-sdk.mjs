#!/usr/bin/env node
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const workerRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const sdkRoot = path.join(workerRoot, 'node_modules', '@cursor', 'sdk');
const esmDir = path.join(sdkRoot, 'dist', 'esm');
const markerPath = path.join(sdkRoot, '.muteki-patched.json');

const PATCHES = [
  {
    file: '614.js',
    name: 'account_sparse_plugins',
    from: 'contentRetries:o.forListing("account"),sparseDirectClones:!0',
    to: 'contentRetries:o.forListing("account"),sparseDirectClones:!0,sparsePluginClones:!0',
  },
  {
    file: '614.js',
    name: 'project_sparse_plugins',
    from: 'contentRetries:o.forListing("project"),sparseDirectClones:!0',
    to: 'contentRetries:o.forListing("project"),sparseDirectClones:!0,sparsePluginClones:!0',
  },
  {
    file: '614.js',
    name: 'plugin_https_proxy_skip_ssh',
    from: 'function $_(e){const t=I_(e);if("error"in t)return null;',
    to: 'function $_(e){if(process.env.HTTPS_PROXY||process.env.https_proxy||process.env.HTTP_PROXY||process.env.http_proxy)return null;const t=I_(e);if("error"in t)return null;',
  },
  {
    file: '614.js',
    name: 'startup_phase_hook',
    from: 'async function aV(e,t,r){const n={config:void 0,plugins:[],pluginBootstrapOutputs:[],cursorRulesService:void 0,getAgentSkills:void 0,subagentsService:void 0,mcpLease:void 0,hooksRuntime:void 0};try{n.config=e.config?await e.config.loadConfig(t):void 0,n.plugins=e.plugins?await e.plugins.loadPlugins(t):[];const o=()=>({workspaceState:t,policy:r,services:n});n.pluginBootstrapOutputs=e.pluginBootstrap?await e.pluginBootstrap.loadPluginBootstrapOutputs(o()):n.pluginBootstrapOutputs,n.mcpLease=e.mcp?await e.mcp.createLease(o()):void 0,n.hooksRuntime=e.hooks?await e.hooks.createHooksRuntime(o()):void 0,e.localExtensibility?.prepareLocalExtensibility&&await e.localExtensibility.prepareLocalExtensibility(o());const s=e.localExtensibility?await e.localExtensibility.loadLocalExtensibility(o()):void 0;void 0!==s&&(oV(s.cursorRulesService),oV(s.subagentsService),Object.assign(n,s));for(const t of e.workspaceServicesContributors??[]){const e=await t.contributeServices(o());void 0!==e&&iV(n,e)}return n}catch(t)',
    to: 'const __mutekiPhase=e=>{try{globalThis[Symbol.for("@cursor/sdk.startupPhase")]?.(e)}catch{}};async function aV(e,t,r){const n={config:void 0,plugins:[],pluginBootstrapOutputs:[],cursorRulesService:void 0,getAgentSkills:void 0,subagentsService:void 0,mcpLease:void 0,hooksRuntime:void 0};try{(e.plugins||e.pluginBootstrap)&&__mutekiPhase("plugins");n.config=e.config?await e.config.loadConfig(t):void 0,n.plugins=e.plugins?await e.plugins.loadPlugins(t):[];const o=()=>({workspaceState:t,policy:r,services:n});n.pluginBootstrapOutputs=e.pluginBootstrap?await e.pluginBootstrap.loadPluginBootstrapOutputs(o()):n.pluginBootstrapOutputs,n.mcpLease=(e.mcp&&__mutekiPhase("mcp"),e.mcp)?await e.mcp.createLease(o()):void 0,n.hooksRuntime=(e.hooks&&__mutekiPhase("hooks"),e.hooks)?await e.hooks.createHooksRuntime(o()):void 0,(e.localExtensibility&&__mutekiPhase("skills"),e.localExtensibility?.prepareLocalExtensibility)&&await e.localExtensibility.prepareLocalExtensibility(o());const s=e.localExtensibility?await e.localExtensibility.loadLocalExtensibility(o()):void 0;void 0!==s&&(oV(s.cursorRulesService),oV(s.subagentsService),Object.assign(n,s));for(const t of e.workspaceServicesContributors??[]){const e=await t.contributeServices(o());void 0!==e&&iV(n,e)}__mutekiPhase("connecting");return n}catch(t)',
  },
  {
    file: 'index.js',
    name: 'resume_turn_checkpoint',
    from: '(r?.resume);if(void 0===r||void 0===e)throw fe(this.agentId,"its last run d',
    to: '(r?.resume);if(r&&r.resume==null&&r.latestCheckpointRef&&r.latestCheckpointRef.blobId!==r.startCheckpointRef?.blobId)return await this.sendImpl({resume:!0},{...t,local:t.local&&{...t.local,force:void 0}},()=>{},r.turnNumber);if(void 0===r||void 0===e)throw fe(this.agentId,"its last run d',
  },
  {
    file: 'index.js',
    name: 'stale_model_validation_cache',
    from: 'resolveLocalModelSelection(t,r,e){const n=(0,lt.Lc)(r)?.trim();return async function(t,r={}){if(void 0===r.listModels)return t;let e=await r.listModels(),n=Zt(t,e);if(void 0===n&&(e=await r.listModels(!0).catch((()=>e)),n=Zt(t,e)),void 0===n)throw new Y.j1(`Cannot use this model: ${t.id}. Available models: ${e.map((t=>t.id)).join(", ")}. Use Cursor.models.list() to discover valid selections.`,{isRetryable:!1});const s=!0===t.maxMode||function(t,r){const e=r.params??[];if(0===e.length)return!1;const n=(t.variants??[]).filter((t=>e.every((r=>t.params.some((t=>t.id.trim()===r.id.trim()&&t.value.trim()===r.value.trim()))))));return n.length>0&&n.every((t=>!0===t.isMaxMode))}(n,t);return{...t,id:n.id,...s?{maxMode:!0}:{}}}(t,{listModels:void 0!==n&&n.length>0?t=>this.listModelsForLocalValidation(n,e,t):void 0})}async resolveLocalModelSelectionUnlessRateLimited(t,r,e){try{return await this.resolveLocalModelSelection(t,r,e)}catch(r){if(r instanceof Y.OE)return t;throw r}}async resolveCreateModelSelection(t,r,e){try{return await(0,Ht.wj)(this.resolveLocalModelSelectionUnlessRateLimited(t,r,e),1e4)}catch(r){if(r instanceof Ht.MU)return dr.v.log(`Model catalog check (GET /v1/models) did not answer within 10000ms; creating the agent with model ${t.id} unchecked. The first send checks it.`),t;throw r}}async listModelsForLocalValidation(t,r,e=!1){',
    to: 'resolveLocalModelSelection(t,r,e){const n=(0,lt.Lc)(r)?.trim(),__mutekiRead={cached:false};return async function(t,r={}){if(void 0===r.listModels)return t;let e=await r.listModels(),n=Zt(t,e);if(void 0===n&&(e=await r.listModels(!0).catch((()=>e)),n=Zt(t,e)),void 0===n)throw new Y.j1(`Cannot use this model: ${t.id}. Available models: ${e.map((t=>t.id)).join(", ")}. Use Cursor.models.list() to discover valid selections.`,{isRetryable:!1});const s=!0===t.maxMode||function(t,r){const e=r.params??[];if(0===e.length)return!1;const n=(t.variants??[]).filter((t=>e.every((r=>t.params.some((t=>t.id.trim()===r.id.trim()&&t.value.trim()===r.value.trim()))))));return n.length>0&&n.every((t=>!0===t.isMaxMode))}(n,t);return{...t,id:n.id,...s?{maxMode:!0}:{}}}(t,{listModels:void 0!==n&&n.length>0?t=>this.listModelsForLocalValidation(n,e,t,__mutekiRead):void 0})}async resolveLocalModelSelectionUnlessRateLimited(t,r,e){try{return await this.resolveLocalModelSelection(t,r,e)}catch(r){if(r instanceof Y.OE)return t;throw r}}async resolveCreateModelSelection(t,r,e){try{return await(0,Ht.wj)(this.resolveLocalModelSelectionUnlessRateLimited(t,r,e),1e4)}catch(r){if(r instanceof Ht.MU)return dr.v.log(`Model catalog check (GET /v1/models) did not answer within 10000ms; creating the agent with model ${t.id} unchecked. The first send checks it.`),t;throw r}}async listModelsForLocalValidation(t,r,e=!1,__mutekiRead){',
  },
  {
    file: 'index.js',
    name: 'stale_model_validation_cache_return',
    from: 'u=a.models;if(void 0===u)return a.refresh??o();const c=performance.now();return void 0!==a.refresh||c<a.retryAtMs&&a.retryAtMs-c<=Qr||o(),e?a.refresh??u:u',
    to: 'u=a.models;if(!e&&__mutekiRead)__mutekiRead.cached=void 0!==u;if(void 0===u)return a.refresh??o();const c=performance.now();return void 0!==a.refresh||!(e&&__mutekiRead?.cached&&a.failures===0)&&c<a.retryAtMs&&a.retryAtMs-c<=Qr||o(),e?a.refresh??u:u',
  },
];

export function applyCursorSdkPatches({ checkOnly = false } = {}) {
  const pkgJsonPath = path.join(sdkRoot, 'package.json');
  if (!fs.existsSync(pkgJsonPath)) {
    throw new Error(`Missing @cursor/sdk installation at ${sdkRoot}`);
  }
  const sdkPkg = JSON.parse(fs.readFileSync(pkgJsonPath, 'utf8'));
  const byFile = new Map();
  for (const rule of PATCHES) {
    if (!byFile.has(rule.file)) byFile.set(rule.file, []);
    byFile.get(rule.file).push(rule);
  }
  const applied = [];
  for (const [fileName, rules] of byFile.entries()) {
    const targetPath = path.join(esmDir, fileName);
    let content = fs.readFileSync(targetPath, 'utf8');
    let modified = false;
    for (const rule of rules) {
      if (content.includes(rule.to)) {
        applied.push({ name: rule.name, status: 'already_patched' });
        continue;
      }
      const hits = content.split(rule.from).length - 1;
      if (hits !== 1) {
        throw new Error(
          `Cannot apply Cursor SDK patch "${rule.name}" on ${fileName} (version ${sdkPkg.version}): expected 1 anchor match, found ${hits}`,
        );
      }
      if (checkOnly) {
        throw new Error(`Cursor SDK patch "${rule.name}" on ${fileName} has not been applied.`);
      }
      content = content.replace(rule.from, rule.to);
      modified = true;
      applied.push({ name: rule.name, status: 'patched' });
    }
    if (modified) {
      const tmp = `${targetPath}.${process.pid}.tmp`;
      fs.writeFileSync(tmp, content, 'utf8');
      fs.renameSync(tmp, targetPath);
    }
  }
  const marker = {
    schema_version: 1,
    sdk_version: sdkPkg.version,
    patches: PATCHES.map((p) => p.name),
  };
  if (!checkOnly) {
    fs.writeFileSync(markerPath, `${JSON.stringify(marker, null, 2)}\n`, 'utf8');
  }
  return { sdkVersion: sdkPkg.version, markerPath, applied };
}

if (path.resolve(process.argv[1] || '') === path.resolve(fileURLToPath(import.meta.url))) {
  const checkOnly = process.argv.includes('--check');
  const result = applyCursorSdkPatches({ checkOnly });
  if (process.argv.includes('--json')) {
    process.stdout.write(`${JSON.stringify(result)}\n`);
  }
}
