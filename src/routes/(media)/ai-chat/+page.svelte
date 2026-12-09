<script lang="ts">
  import { onMount, tick } from "svelte";
  import { invoke } from "@tauri-apps/api/core";
  import { t } from "$lib/i18n";
  import NavIcon from "#components/shell/NavIcon.svelte";

  interface TextModel {
    id: string;
    label: string;
  }

  interface Turn {
    role: "user" | "model";
    text: string;
  }

  let models = $state<TextModel[]>([]);
  let model = $state("");
  let turns = $state<Turn[]>([]);
  let draft = $state("");
  let busy = $state(false);
  let error = $state("");
  let thread = $state<HTMLDivElement | null>(null);

  function errorText(e: unknown): string {
    const raw = e instanceof Error ? e.message : String(e ?? "");
    if (raw.startsWith("PROVIDER_NOT_CONFIGURED")) return $t("aichat.no_key") as string;
    if (raw.startsWith("PROVIDER_KEY_REJECTED")) return $t("aichat.bad_key") as string;
    if (raw.startsWith("PROVIDER_RATE_LIMITED")) return $t("aichat.rate_limited") as string;
    return raw;
  }

  async function toBottom() {
    await tick();
    thread?.scrollTo({ top: thread.scrollHeight });
  }

  async function send() {
    const text = draft.trim();
    if (busy || !model || !text) return;
    draft = "";
    error = "";
    busy = true;
    turns = [...turns, { role: "user", text }];
    void toBottom();
    try {
      const answer = await invoke<string>("ai_chat_say", { model, turns });
      turns = [...turns, { role: "model", text: answer }];
    } catch (e) {
      error = errorText(e);
      // The question stays on screen; sending again repeats it rather than
      // losing what was typed.
    }
    busy = false;
    void toBottom();
  }

  function onKey(e: KeyboardEvent) {
    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      void send();
    }
  }

  function clear() {
    turns = [];
    error = "";
  }

  onMount(async () => {
    try {
      models = await invoke<TextModel[]>("ai_chat_models");
      if (models.length) model = models[0].id;
    } catch (e) {
      error = errorText(e);
    }
  });
</script>

<section class="chat">
  <header class="chat-head">
    <NavIcon icon="guildchat" size={56} />
    <div>
      <h1>{$t("aichat.title")}</h1>
      <p class="chat-sub">{$t("aichat.subtitle")}</p>
    </div>
  </header>

  <div class="chat-bar">
    <span id="chat-model-label">{$t("aichat.model_label")}</span>
    {#if models.length}
      <select aria-labelledby="chat-model-label" bind:value={model}>
        {#each models as m (m.id)}
          <option value={m.id}>{m.label}</option>
        {/each}
      </select>
    {:else}
      <p class="chat-hint">{$t("aichat.no_models")}</p>
    {/if}
    <button type="button" class="chat-clear" onclick={clear} disabled={turns.length === 0}>
      {$t("aichat.clear")}
    </button>
  </div>

  {#if error}
    <p class="chat-error" role="alert">{error}</p>
  {/if}

  <div class="chat-thread" bind:this={thread}>
    {#if turns.length === 0}
      <p class="chat-hint">{$t("aichat.empty")}</p>
    {:else}
      {#each turns as turn, i (i)}
        <div class="chat-turn" class:mine={turn.role === "user"}>
          <span class="chat-who">{turn.role === "user" ? $t("aichat.you") : $t("aichat.model")}</span>
          <p class="chat-text">{turn.text}</p>
        </div>
      {/each}
    {/if}
    {#if busy}
      <p class="chat-hint" role="status" aria-live="polite">{$t("aichat.thinking")}</p>
    {/if}
  </div>

  <div class="chat-send">
    <textarea
      rows="3"
      bind:value={draft}
      onkeydown={onKey}
      placeholder={$t("aichat.placeholder")}
      aria-label={$t("aichat.placeholder")}
    ></textarea>
    <button type="button" class="chat-go" disabled={busy || !model || !draft.trim()} onclick={send}>
      {busy ? $t("aichat.sending") : $t("aichat.send")}
    </button>
  </div>
</section>

<style>
  .chat {
    display: flex;
    flex-direction: column;
    gap: 16px;
    padding: 24px 28px 32px;
    max-width: 900px;
    height: 100%;
    box-sizing: border-box;
  }

  .chat-head {
    display: flex;
    align-items: center;
    gap: 16px;
  }

  .chat-head h1 {
    margin: 0;
    font-size: 1.45rem;
  }

  .chat-sub {
    margin: 4px 0 0;
    color: var(--text-muted, #9aa0a6);
  }

  .chat-bar {
    display: flex;
    align-items: center;
    gap: 10px;
    flex-wrap: wrap;
  }

  .chat-bar > span {
    font-size: 0.85rem;
    color: var(--text-muted, #9aa0a6);
  }

  select,
  textarea {
    padding: 9px 11px;
    border-radius: 10px;
    border: 1px solid var(--border, rgba(255, 255, 255, 0.14));
    background: var(--surface-2, rgba(255, 255, 255, 0.04));
    color: inherit;
    font: inherit;
  }

  .chat-clear {
    margin-left: auto;
    padding: 8px 14px;
    border-radius: 10px;
    border: 1px solid var(--border, rgba(255, 255, 255, 0.14));
    background: transparent;
    color: inherit;
    cursor: pointer;
  }

  .chat-clear:disabled {
    opacity: 0.4;
    cursor: default;
  }

  .chat-error {
    margin: 0;
    padding: 10px 14px;
    border-radius: 10px;
    background: var(--danger-bg, rgba(220, 70, 70, 0.14));
    color: var(--danger-fg, #ff9a9a);
  }

  .chat-thread {
    flex: 1;
    min-height: 240px;
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    gap: 12px;
    padding: 14px;
    border-radius: 12px;
    background: var(--surface-2, rgba(255, 255, 255, 0.04));
  }

  .chat-turn {
    max-width: 85%;
    padding: 10px 13px;
    border-radius: 12px;
    background: var(--surface-1, rgba(255, 255, 255, 0.06));
  }

  .chat-turn.mine {
    align-self: flex-end;
    background: var(--accent, #4c8dff);
    color: #fff;
  }

  .chat-who {
    display: block;
    font-size: 0.75rem;
    opacity: 0.7;
    margin-bottom: 3px;
  }

  .chat-text {
    margin: 0;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }

  .chat-hint {
    margin: 0;
    font-size: 0.85rem;
    color: var(--text-muted, #9aa0a6);
  }

  .chat-send {
    display: flex;
    gap: 10px;
    align-items: flex-end;
  }

  .chat-send textarea {
    flex: 1;
    resize: vertical;
  }

  .chat-go {
    padding: 12px 18px;
    border: none;
    border-radius: 12px;
    background: var(--accent, #4c8dff);
    color: #fff;
    font-size: 1rem;
    font-weight: 600;
    cursor: pointer;
    white-space: nowrap;
  }

  .chat-go:disabled {
    opacity: 0.5;
    cursor: default;
  }
</style>
