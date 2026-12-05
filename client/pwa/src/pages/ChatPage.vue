<script setup lang="ts">
import { nextTick, onBeforeUnmount, onMounted, ref } from 'vue'
import { agentGateway, ApiError, ChatReplyTimeoutError, type ChatMessage } from '@/api'
import AppIcon from '@/components/AppIcon.vue'
import ChatRichContent from '@/components/ChatRichContent.vue'
import MarkdownContent from '@/components/MarkdownContent.vue'
import PageState from '@/components/PageState.vue'
import ReferenceCard from '@/components/ReferenceCard.vue'
import UiButton from '@/components/UiButton.vue'
import { time } from '@/utils/format'
/** この時間を超えても応答が届かなければ「時間がかかっています」を表示する。 */
const SLOW_HINT_AFTER_MS = 20_000
const messages = ref<ChatMessage[]>([]); const draft = ref(''); const loading = ref(true); const sending = ref(false); const slow = ref(false); const error = ref(''); const thread = ref<HTMLElement>()
// PDFは通常のチャット履歴と分離して扱う。
const pdfInput = ref<HTMLInputElement>()
const pdfBusy = ref(false)
const pdfError = ref('')
const pdfDocument = ref<import('@/api').PdfDocument | null>(null)
const pdfAnalyzing = ref(false)
const pdfConsent = ref(false)

// 応答待ち（ポーリング）を、画面を離れたときに止めるための AbortController。
let pending: AbortController | undefined
async function scrollToLatest() { await nextTick(); thread.value?.scrollTo({ top: thread.value.scrollHeight, behavior: 'smooth' }) }
function describeError(cause: unknown): string {
  // 同期的な事前チェックの拒否（キー未設定 400 / 処理中 409 / レート制限 429）はサーバーの案内文をそのまま出す。
  if (cause instanceof ApiError && cause.serverMessage && [400, 409, 429].includes(cause.status ?? 0)) return cause.serverMessage
  if (cause instanceof ChatReplyTimeoutError) return 'エージェントの応答を待ちきれませんでした。しばらくしてから、画面を開き直して履歴を確認してください。'
  if (cause instanceof ApiError && cause.status === 401) return 'ログインの有効期限が切れました。ログインし直してください。'
  return 'メッセージを送信できませんでした。'
}
/** 応答待ちの共通処理（送信直後・リロード後の再開の両方）。待機中は入力を無効化しタイピング表示を出す。 */
async function awaitReply(wait: (options: { signal: AbortSignal; onTick: (info: { elapsedMs: number }) => void }) => Promise<ChatMessage>) {
  pending?.abort(); const controller = new AbortController(); pending = controller
  sending.value = true; slow.value = false
  try {
    const reply = await wait({ signal: controller.signal, onTick: ({ elapsedMs }) => { slow.value = elapsedMs >= SLOW_HINT_AFTER_MS } })
    messages.value.push(reply)
  } catch (cause) {
    if (controller.signal.aborted) return
    error.value = describeError(cause)
    throw cause
  } finally {
    if (pending === controller) { sending.value = false; slow.value = false; pending = undefined; await scrollToLatest() }
  }
}
async function load() {
  try {
    messages.value = await agentGateway.listChatMessages(); await scrollToLatest()
    // 直近が自分の発言のままなら、応答待ち（サーバーはバックグラウンドで生成中）の可能性がある。リロードしても待ちを再開する。
    const last = messages.value.at(-1)
    if (last?.role === 'user') awaitReply((options) => agentGateway.waitForChatReply(last.id, options)).catch(() => undefined)
  } catch { error.value = 'チャット履歴を取得できません。' } finally { loading.value = false }
}
async function send() {
  const content = draft.value.trim(); if (!content || sending.value) return
  draft.value = ''; error.value = ''
  const local: ChatMessage = { id: `local-${Date.now()}`, role: 'user', content, createdAt: new Date().toISOString() }
  messages.value.push(local); await scrollToLatest()
  try { await awaitReply((options) => agentGateway.sendChatMessage(content, options)) } catch (cause) {
    // 同期的に拒否された（サーバーに保存されていない）発言は取り消して下書きへ戻し、そのまま再送できるようにする。
    if (cause instanceof ApiError && [400, 409, 429].includes(cause.status ?? 0)) { messages.value = messages.value.filter((message) => message !== local); draft.value = content }
  }
}
async function selectPdf(event: Event) {
  const input = event.target as HTMLInputElement
  const file = input.files?.[0]
  input.value = ''
  if (!file) return

  pdfError.value = ''
  pdfDocument.value = null
  pdfConsent.value = false

  if (file.type !== 'application/pdf' && !file.name.toLowerCase().endsWith('.pdf')) {
    pdfError.value = 'PDFファイルを選択してください。'
    return
  }

  pdfBusy.value = true
  try {
    const uploaded = await agentGateway.uploadPdf(file)
    pdfDocument.value = await agentGateway.extractPdf(uploaded.id)
  } catch (cause) {
    if (cause instanceof ApiError && cause.status === 401) {
      pdfError.value = 'ログインの有効期限が切れました。ログインし直してください。'
    } else if (cause instanceof ApiError && cause.serverMessage) {
      pdfError.value = cause.serverMessage
    } else {
      pdfError.value = 'PDFのアップロードまたはテキスト抽出に失敗しました。'
    }
  } finally {
    pdfBusy.value = false
  }
}
async function analyzePdf() {
  const document = pdfDocument.value
  if (!document || document.status !== 'extracted' || !pdfConsent.value || pdfAnalyzing.value) return

  pdfError.value = ''
  pdfAnalyzing.value = true
  try {
    pdfDocument.value = await agentGateway.analyzePdf(document.id, true)
    pdfConsent.value = false
  } catch (cause) {
    if (cause instanceof ApiError && cause.status === 401) {
      pdfError.value = 'ログインの有効期限が切れました。ログインし直してください。'
    } else if (cause instanceof ApiError && cause.serverMessage) {
      pdfError.value = cause.serverMessage
    } else {
      pdfError.value = 'PDFのGemini分析に失敗しました。'
    }
  } finally {
    pdfAnalyzing.value = false
  }
}
function keydown(event: KeyboardEvent) { if (event.key === 'Enter' && !event.shiftKey) { event.preventDefault(); send() } }
onMounted(load)
onBeforeUnmount(() => pending?.abort())
</script>
<template><section class="chat-page"><div class="chat-intro"><div><h2>エージェントと話す</h2><p>Enter で送信、Shift + Enter で改行。Markdown の入力と表示に対応しています。</p></div><RouterLink to="/notes" class="text-link">共有ノート</RouterLink></div><PageState :loading="loading" :error="error"/><div v-if="!loading" ref="thread" class="thread"><article v-for="message in messages" :key="message.id" class="message" :class="message.role"><div class="avatar"><AppIcon :name="message.role === 'agent' ? 'smart_toy' : 'person'" /></div><div class="message-body"><div class="message-meta"><strong>{{ message.role === 'agent' ? 'Agent Desk' : 'あなた' }}</strong><time>{{ time(message.createdAt) }}</time></div><MarkdownContent :source="message.content" /><ChatRichContent :embeds="message.embeds" :files="message.files" /><ReferenceCard v-for="reference in message.references" :key="`${message.id}-${reference.href}`" :reference="reference" /></div></article><div v-if="sending" class="typing" role="status"><span></span><span></span><span></span> エージェントが入力中<em v-if="slow">（時間がかかっています。しばらくお待ちください）</em></div></div><section class="pdf-panel" aria-label="PDF読み込み"><div class="pdf-heading"><strong>PDFを読み込む</strong><span>PDFはローカルでテキスト抽出します</span></div><input ref="pdfInput" class="pdf-file-input" type="file" accept="application/pdf,.pdf" @change="selectPdf" /><UiButton variant="secondary" icon="upload_file" :disabled="pdfBusy" @click="pdfInput?.click()">{{ pdfBusy ? 'PDFを処理中…' : 'PDFを選択' }}</UiButton><p v-if="pdfError" class="pdf-error" role="alert">{{ pdfError }}</p><div v-if="pdfDocument" class="pdf-preview"><div class="pdf-preview-meta"><strong>{{ pdfDocument.original_name }}</strong><span>{{ pdfDocument.page_count ?? '—' }} ページ · {{ pdfDocument.status === 'extracted' ? '抽出完了' : pdfDocument.status }}</span></div><pre v-if="pdfDocument.extracted_text" class="pdf-text">{{ pdfDocument.extracted_text }}</pre><p v-else class="pdf-error">抽出テキストがありません。</p><p class="pdf-notice">抽出内容はこの画面内のプレビューだけに表示され、通常のチャット履歴には送信されません。</p><div v-if="pdfDocument.status === 'extracted'" class="pdf-consent"><label><input v-model="pdfConsent" type="checkbox" :disabled="pdfAnalyzing" /> 抽出されたテキストをGeminiに送信して分析することに同意します。PDFファイル自体は送信されません。</label><UiButton variant="secondary" icon="auto_awesome" :disabled="!pdfConsent || pdfAnalyzing" @click="analyzePdf">{{ pdfAnalyzing ? 'Geminiで分析中…' : '同意してGeminiで分析' }}</UiButton></div><div v-if="pdfDocument.status === 'completed' && pdfDocument.analysis_result" class="pdf-analysis"><strong>Geminiの分析結果</strong><MarkdownContent :source="pdfDocument.analysis_result" /></div></div></section><form class="composer" @submit.prevent="send"><textarea v-model="draft" :disabled="sending" placeholder="メッセージを入力" aria-label="メッセージ" @keydown="keydown" /><div><span>Markdown 対応</span><UiButton icon="send" :disabled="!draft.trim() || sending" type="submit"><b>送信</b></UiButton></div></form></section></template>
<style scoped>.pdf-panel{margin:12px 0;border:1px solid var(--line);padding:12px;background:#fff}.pdf-heading{display:flex;gap:10px;align-items:baseline;margin-bottom:10px}.pdf-heading strong{font-size:13px}.pdf-heading span,.pdf-preview-meta span{font-size:11px;color:#667085}.pdf-file-input{display:none}.pdf-preview{margin-top:12px}.pdf-preview-meta{display:flex;justify-content:space-between;gap:8px;flex-wrap:wrap}.pdf-preview-meta strong{font-size:12px}.pdf-text{max-height:260px;overflow:auto;white-space:pre-wrap;overflow-wrap:anywhere;background:#f8fafc;border:1px solid var(--line);padding:10px;font-size:12px;line-height:1.5}.pdf-notice{font-size:11px;color:#667085}.pdf-consent{display:grid;gap:10px;margin-top:12px;padding:12px;background:#f8fafc;border:1px solid var(--line)}.pdf-consent label{display:flex;gap:8px;align-items:flex-start;font-size:12px;line-height:1.5}.pdf-consent input{margin-top:2px;flex:none}.pdf-analysis{margin-top:16px;padding:12px;border:1px solid var(--primary-border);background:var(--primary-soft);font-size:13px}.pdf-analysis>strong{display:block;margin-bottom:8px}.pdf-error{font-size:12px;color:#b42318}.chat-page{max-width:820px;margin:0 auto}.chat-intro{display:flex;justify-content:space-between;align-items:end;border-bottom:1px solid var(--line);padding-bottom:15px}.chat-intro h2{font-size:23px;margin:0}.chat-intro p{font-size:12px;color:#667085;margin:5px 0 0}.text-link{font-size:13px;color:var(--primary);white-space:nowrap}.thread{min-height:calc(100dvh - 276px);max-height:calc(100dvh - 276px);overflow-y:auto;padding:18px 2px}.message{display:flex;gap:10px;margin-bottom:18px;max-width:92%}.message.user{margin-left:auto;flex-direction:row-reverse}.avatar{width:30px;height:30px;display:grid;place-items:center;color:var(--primary);background:var(--primary-soft);border:1px solid var(--primary-border);border-radius:2px;flex:none}.user .avatar{color:#475467;background:#f2f4f7;border-color:#d0d5dd}.message-body{min-width:0;flex:1}.message-meta{display:flex;gap:8px;align-items:center;margin-bottom:5px}.message-meta strong{font-size:12px}.message-meta time{font-size:11px;color:#667085}.user .message-meta{justify-content:end}.user .message-body{background:var(--primary-soft);border-left:3px solid var(--primary);padding:10px 12px}.agent .message-body{border-left:2px solid var(--line);padding:3px 0 3px 12px}.typing{font-size:12px;color:#667085;display:flex;gap:4px;align-items:center}.typing em{font-style:normal;margin-left:4px}.typing span{width:5px;height:5px;background:#667085;border-radius:50%}.composer{border:1px solid var(--field);border-radius:2px;background:#fff;padding:8px}.composer textarea{border:0;resize:none;width:100%;min-height:70px;outline:0;line-height:1.5}.composer>div{border-top:1px solid #e4e7ec;padding-top:7px;display:flex;align-items:center;justify-content:space-between}.composer span{font-size:11px;color:#667085}.composer button{display:flex;align-items:center;gap:5px;min-height:32px;padding:0 11px}.composer button:disabled{opacity:.5}@media(max-width:640px){.chat-page{margin:0 -16px}.chat-intro{padding:0 16px 12px}.chat-intro h2{font-size:19px}.chat-intro p{max-width:270px}.thread{padding:16px;min-height:calc(100dvh - 260px);max-height:calc(100dvh - 260px)}.message{max-width:100%;margin-bottom:15px}.composer{position:sticky;bottom:64px;border-left:0;border-right:0;border-bottom:0;padding:8px 16px}.composer textarea{min-height:56px}.composer b{display:none}}</style>
