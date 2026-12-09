<script lang="ts">
  import { onDestroy, onMount } from "svelte";
  import { convertFileSrc, invoke } from "@tauri-apps/api/core";
  import { t } from "$lib/i18n";
  import NavIcon from "#components/shell/NavIcon.svelte";
  import {
    errorText,
    formatCredits,
    generateBudget,
    generateCreate,
    generateModels,
    generateQuote,
    generateSchema,
    generateSubmit,
    generateVersions,
    onGenerateProgress,
    type BudgetView,
    type GenVersion,
    type ModelSchema,
    type ModelSummary,
    type QuoteView,
  } from "$lib/canvas/generate/client";

  const WORKSPACE = "home";

  let models = $state<ModelSummary[]>([]);
  let model = $state("");
  let schema = $state<ModelSchema | null>(null);
  let params = $state<Record<string, unknown>>({});
  let prompt = $state("");
  let budget = $state<BudgetView | null>(null);
  let ceilingDraft = $state(0);
  let quote = $state<QuoteView | null>(null);
  let shots = $state<GenVersion[]>([]);
  let busy = $state(false);
  let status = $state("");
  let error = $state("");
  let nodeId = "";
  let stop: (() => void) | null = null;

  const imageModels = $derived(models.filter((m) => m.kind === "image"));
  const choices = $derived(
    (schema?.params ?? []).filter((p) => p.editable && p.options && p.options.length > 1),
  );

  function fileSrc(path: string): string {
    try {
      return convertFileSrc(path);
    } catch {
      return "";
    }
  }

  async function loadBudget() {
    try {
      budget = await generateBudget(WORKSPACE);
      ceilingDraft = budget.ceiling;
    } catch (e) {
      error = errorText(e);
    }
  }

  async function pickModel(next: string) {
    model = next;
    schema = null;
    params = {};
    quote = null;
    if (!next) return;
    try {
      const s = await generateSchema(next);
      schema = s;
      const start: Record<string, unknown> = {};
      for (const p of s.params) if (p.default !== undefined && p.default !== null) start[p.name] = p.default;
      params = start;
    } catch (e) {
      error = errorText(e);
    }
  }

  function setParam(name: string, value: unknown) {
    params = { ...params, [name]: value };
    quote = null;
  }

  async function saveCeiling() {
    const n = Number(ceilingDraft);
    if (!Number.isFinite(n) || n < 0) return;
    error = "";
    try {
      budget = await generateBudget(WORKSPACE, { ceiling: n });
      ceilingDraft = budget.ceiling;
    } catch (e) {
      error = errorText(e);
    }
  }

  async function makePicture() {
    if (busy || !model || !prompt.trim()) return;
    busy = true;
    error = "";
    quote = null;
    status = $t("aiimage.status_starting") as string;
    try {
      const made = await generateCreate(model, prompt.trim(), params, prompt.trim().slice(0, 60));
      nodeId = made.nodeId;
      const q = await generateQuote(nodeId);
      quote = q;
      if (!q.fitsBudget) {
        error = q.reason ? errorText(q.reason) : ($t("aiimage.over_budget") as string);
        busy = false;
        status = "";
        return;
      }
      status = $t("aiimage.status_drawing") as string;
      await generateSubmit(nodeId, q.quoteId);
    } catch (e) {
      error = errorText(e);
      busy = false;
      status = "";
    }
  }

  async function collect() {
    if (!nodeId) return;
    try {
      const v = await generateVersions(nodeId);
      if (v.versions.length) shots = [...v.versions].reverse().concat(shots);
    } catch (e) {
      error = errorText(e);
    }
    void loadBudget();
  }

  async function reveal(path: string) {
    try {
      await invoke("reveal_file", { path });
    } catch (e) {
      error = errorText(e);
    }
  }

  onMount(() => {
    void (async () => {
      try {
        models = await generateModels();
        const first = models.find((m) => m.kind === "image");
        if (first) await pickModel(first.model);
      } catch (e) {
        error = errorText(e);
      }
      await loadBudget();
    })();

    const off = onGenerateProgress((p) => {
      if (p.nodeId !== nodeId) return;
      if (p.status) status = p.status;
      if (p.state === "done") {
        busy = false;
        status = "";
        void collect();
      } else if (p.state === "failed" || p.state === "uncertain") {
        busy = false;
        status = "";
        error = p.error ? errorText(p.error) : ($t("aiimage.failed") as string);
        void loadBudget();
      }
    });
    void off.then((f) => {
      stop = f;
    });
  });

  onDestroy(() => stop?.());
</script>

<section class="ai">
  <header class="ai-head">
    <NavIcon icon="palette" size={56} />
    <div>
      <h1>{$t("aiimage.title")}</h1>
      <p class="ai-sub">{$t("aiimage.subtitle")}</p>
    </div>
  </header>

  {#if error}
    <p class="ai-error" role="alert">{error}</p>
  {/if}

  <div class="ai-body">
    <div class="ai-form">
      <label class="ai-field">
        <span>{$t("aiimage.prompt_label")}</span>
        <textarea
          rows="5"
          bind:value={prompt}
          placeholder={$t("aiimage.prompt_placeholder")}
          oninput={() => (quote = null)}
        ></textarea>
      </label>

      <div class="ai-field">
        <span id="ai-model-label">{$t("aiimage.model_label")}</span>
        {#if imageModels.length}
          <select
            aria-labelledby="ai-model-label"
            value={model}
            onchange={(e) => pickModel(e.currentTarget.value)}
          >
            {#each imageModels as m (m.model)}
              <option value={m.model}>{m.name}</option>
            {/each}
          </select>
        {:else}
          <p class="ai-hint">{$t("aiimage.no_models")}</p>
        {/if}
      </div>

      {#each choices as spec (spec.name)}
        <div class="ai-field">
          <span>{spec.name}</span>
          <div class="ai-chips">
            {#each spec.options ?? [] as opt (opt)}
              <button
                type="button"
                class="ai-chip"
                class:on={String(params[spec.name] ?? "") === opt}
                onclick={() => setParam(spec.name, opt)}>{opt}</button
              >
            {/each}
          </div>
        </div>
      {/each}

      <div class="ai-field">
        <span id="ai-budget-label">{$t("aiimage.budget_label")}</span>
        <div class="ai-budget">
          <input
            type="number"
            min="0"
            step="1"
            aria-labelledby="ai-budget-label"
            bind:value={ceilingDraft}
          />
          <button type="button" onclick={saveCeiling}>{$t("aiimage.budget_save")}</button>
        </div>
        {#if budget}
          <p class="ai-hint">{$t("aiimage.budget_left")} {formatCredits(budget.left)}</p>
        {/if}
      </div>

      {#if quote}
        <p class="ai-hint">
          {#if quote.credits > 0}
            {$t("aiimage.price")} {formatCredits(quote.credits)}
          {:else}
            {$t("aiimage.price_free")}
          {/if}
        </p>
      {/if}

      <button
        type="button"
        class="ai-go"
        disabled={busy || !model || !prompt.trim()}
        onclick={makePicture}
      >
        {busy ? $t("aiimage.working") : $t("aiimage.create")}
      </button>

      {#if status}
        <p class="ai-hint" role="status" aria-live="polite">{status}</p>
      {/if}
    </div>

    <div class="ai-shots">
      <h2>{$t("aiimage.results")}</h2>
      {#if shots.length === 0}
        <p class="ai-hint">{$t("aiimage.empty")}</p>
      {:else}
        <div class="ai-grid">
          {#each shots as shot (shot.assetPath)}
            <figure class="ai-shot">
              <img src={fileSrc(shot.assetPath)} alt={shot.prompt ?? ""} loading="lazy" />
              <figcaption>
                <button type="button" onclick={() => reveal(shot.assetPath)}
                  >{$t("aiimage.reveal")}</button
                >
              </figcaption>
            </figure>
          {/each}
        </div>
      {/if}
    </div>
  </div>
</section>

<style>
  .ai {
    display: flex;
    flex-direction: column;
    gap: 20px;
    padding: 24px 28px 40px;
    max-width: 1200px;
  }

  .ai-head {
    display: flex;
    align-items: center;
    gap: 16px;
  }

  .ai-head h1 {
    margin: 0;
    font-size: 1.45rem;
  }

  .ai-sub {
    margin: 4px 0 0;
    color: var(--text-muted, #9aa0a6);
  }

  .ai-error {
    margin: 0;
    padding: 10px 14px;
    border-radius: 10px;
    background: var(--danger-bg, rgba(220, 70, 70, 0.14));
    color: var(--danger-fg, #ff9a9a);
  }

  .ai-body {
    display: grid;
    grid-template-columns: minmax(300px, 380px) 1fr;
    gap: 28px;
    align-items: start;
  }

  @media (max-width: 900px) {
    .ai-body {
      grid-template-columns: 1fr;
    }
  }

  .ai-form {
    display: flex;
    flex-direction: column;
    gap: 16px;
  }

  .ai-field {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .ai-field > span {
    font-size: 0.85rem;
    color: var(--text-muted, #9aa0a6);
  }

  textarea,
  select,
  input[type="number"] {
    width: 100%;
    padding: 9px 11px;
    border-radius: 10px;
    border: 1px solid var(--border, rgba(255, 255, 255, 0.14));
    background: var(--surface-2, rgba(255, 255, 255, 0.04));
    color: inherit;
    font: inherit;
    resize: vertical;
  }

  .ai-chips {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }

  .ai-chip {
    padding: 6px 12px;
    border-radius: 999px;
    border: 1px solid var(--border, rgba(255, 255, 255, 0.14));
    background: transparent;
    color: inherit;
    cursor: pointer;
  }

  .ai-chip.on {
    background: var(--accent, #4c8dff);
    border-color: transparent;
    color: #fff;
  }

  .ai-budget {
    display: flex;
    gap: 8px;
  }

  .ai-budget button {
    padding: 8px 14px;
    border-radius: 10px;
    border: 1px solid var(--border, rgba(255, 255, 255, 0.14));
    background: transparent;
    color: inherit;
    cursor: pointer;
    white-space: nowrap;
  }

  .ai-hint {
    margin: 0;
    font-size: 0.85rem;
    color: var(--text-muted, #9aa0a6);
  }

  .ai-go {
    padding: 12px 18px;
    border: none;
    border-radius: 12px;
    background: var(--accent, #4c8dff);
    color: #fff;
    font-size: 1rem;
    font-weight: 600;
    cursor: pointer;
  }

  .ai-go:disabled {
    opacity: 0.5;
    cursor: default;
  }

  .ai-shots h2 {
    margin: 0 0 12px;
    font-size: 1.05rem;
  }

  .ai-grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(220px, 1fr));
    gap: 14px;
  }

  .ai-shot {
    margin: 0;
    border-radius: 12px;
    overflow: hidden;
    background: var(--surface-2, rgba(255, 255, 255, 0.04));
  }

  .ai-shot img {
    display: block;
    width: 100%;
    height: auto;
  }

  .ai-shot figcaption {
    padding: 8px;
    text-align: center;
  }

  .ai-shot figcaption button {
    border: none;
    background: transparent;
    color: var(--accent, #4c8dff);
    cursor: pointer;
    font: inherit;
  }
</style>
