<script setup lang="ts">
import { onMounted, onUnmounted, ref, computed } from 'vue'
import { useDeviceUI } from './composables/useDeviceUI'
import { notesStore, updateStreak, resetStats, initStats, initTheme, showToast, navigateTo } from './store/notesStore'
import { listNotes, saveNote, updateNote, deleteNote, deleteAllNotes, togglePinNote, searchNotesText } from './services/databaseService'
import { getEmbedding, resolveEmbeddingCacheKey } from './services/embeddingService'
import { prepareCapture } from './services/captureService'
import { createLlamaClient } from '@bosguega/llama-cpp'
import { listen } from '@tauri-apps/api/event'
import { buildNotesContext, generateAnswer, summarizeResults } from './services/llmService'
import { askWithTools } from './services/toolChat'
import { isWebSearchRequested } from './utils/webIntent'
import { getChatConfig, tauriStore } from './services/tauriStore'
import { reindexNotes } from './services/reindexService'
import { searchBySimilarity } from './services/similarityService'
import { detectDuplicates, findRelatedNotes } from './services/relatedNotesService'
import { createLatestRequestGate } from './utils/latestRequest'
import { filterNotes, noteMatchesFilters } from './utils/searchFilters'
import type { ApiErrorLike } from './types'
import type { Note, SearchResult } from './types'
import ChatPanel from './components/ChatPanel.vue'
import NoteForm from './components/NoteForm.vue'
import ResultsList from './components/ResultsList.vue'
import SearchBox from './components/SearchBox.vue'
import InsightsView from './components/InsightsView.vue'
import QuickCaptureModal from './components/QuickCaptureModal.vue'
import SettingsView from './views/SettingsView.vue'
import DeviceToolbar from './components/DeviceToolbar.vue'
import MobileLayout from './layouts/MobileLayout.vue'
import DesktopLayout from './layouts/DesktopLayout.vue'

const isDev = import.meta.env.DEV
const noteFormRef = ref<InstanceType<typeof NoteForm> | null>(null)
const searchBoxRef = ref<InstanceType<typeof SearchBox> | null>(null)
const { resolvedMode } = useDeviceUI()
// Guarda o recarregamento disparado pelo evento `memories-updated` (notas que
// chegam pelo servidor de sync do Android): impede que um reload lento
// sobrescreva uma ação mais recente do usuário.
const reloadNotesGate = createLatestRequestGate()
let syncUnlisten: (() => void) | null = null

const isDesktop = computed(() => resolvedMode.value === 'desktop' || resolvedMode.value === 'tablet')

async function loadNotes() {
    notesStore.notes = await listNotes()
}

// Displayed results: either similarity results or all notes, filtered
const displayedResults = computed(() => {
    // Com uma busca ativa, a lista reflete apenas os resultados dela.
    // Assim uma busca sem correspondências mostra o estado vazio em vez de todas as notas.
    const list = notesStore.searchActive
        ? notesStore.results
        : notesStore.notes.map(note => ({ note, score: 0 }))

    return list.filter(r => noteMatchesFilters(r.note, notesStore.filters))
})

// Os filtros são aplicados ANTES da busca para que o limite de resultados seja
// preenchido por notas que o usuário realmente verá, e não por notas descartadas.
function searchCandidates(notes: Note[]): Note[] {
    return filterNotes(notes, notesStore.filters)
}

/** Notas relacionadas à nota em edição, calculadas a partir do embedding já existente. */
const relatedNotes = computed<SearchResult[]>(() => {
    const note = notesStore.editingNote
    if (!note) return []
    return findRelatedNotes(notesStore.notes, note)
})

async function createNote(
    rawContent: string,
    rawTags = '',
    pinned = false,
    reminder_at: string | null = null,
    detectUrls = notesStore.autoDetectUrls,
    urlsText = '',
): Promise<boolean> {
    let saved = false
    await runAction(async () => {
        const prepared = prepareCapture(rawContent, rawTags, detectUrls, urlsText)
        if (prepared.error) throw new Error(prepared.error)

        const { content, tags, urls } = prepared
        let embedding: number[] = []
        try {
            embedding = await getEmbedding(content)
        } catch (e) {
            console.warn('Não foi possível gerar embedding (llama-server de embeddings indisponível). Nota será salva sem embedding semântico:', e)
        }

        if (notesStore.editingNote) {
            const editing = notesStore.editingNote
            const previousEmbedding = editing.parsedEmbedding ?? []
            const effectiveEmbedding = embedding.length > 0 ? embedding : previousEmbedding

            await updateNote(editing.id, content, effectiveEmbedding, tags, pinned, reminder_at, urls)
            const freshNotes = await listNotes()
            const updatedNote = freshNotes.find(note => note.id === editing.id)
            if (!updatedNote) throw new Error('A nota foi atualizada, mas não foi possível recarregá-la.')

            notesStore.notes = notesStore.notes.map(note => note.id === updatedNote.id ? updatedNote : note)
            notesStore.results = notesStore.results.map(result => result.note.id === updatedNote.id ? { ...result, note: updatedNote } : result)
            checkDuplicates(content, effectiveEmbedding, updatedNote.id)
            notesStore.editingNote = null
            showToast('Nota atualizada com sucesso!', 'success')
            navigateTo('search')
        } else {
            const note = await saveNote(content, embedding, tags, pinned, reminder_at, 'manual', urls)
            note.parsedEmbedding = embedding.length > 0 ? embedding : undefined
            notesStore.notes = [note, ...notesStore.notes]
            updateStreak()
            checkDuplicates(content, embedding, note.id)
            showToast('Nota salva com sucesso!', 'success')
            navigateTo('search')
        }
        saved = true
    }, notesStore.editingNote ? 'Atualizando nota...' : 'Salvando nota...')
    return saved
}

/**
 * Avisa o usuário quando a nota salva é praticamente igual a outras já existentes.
 * Apenas informa: nada é apagado ou substituído automaticamente.
 */
function checkDuplicates(content: string, embedding: number[], savedId: number) {
    const duplicates = detectDuplicates(notesStore.notes, content, embedding, savedId)
    notesStore.duplicateWarning = duplicates.length > 0 ? { savedId, notes: duplicates } : null
}

function dismissDuplicateWarning() {
    notesStore.duplicateWarning = null
}

function startEdit(note: Note) {
    notesStore.editingNote = note
    navigateTo('add')
}

async function handleTogglePin(id: number) {
    try {
        const isPinned = await togglePinNote(id)
        notesStore.notes = notesStore.notes.map(n => n.id === id ? { ...n, pinned: isPinned } : n)
        // Sort notes: pinned first, then newest
        notesStore.notes.sort((a, b) => {
            if (a.pinned === b.pinned) return b.id - a.id
            return a.pinned ? -1 : 1
        })
        notesStore.results = notesStore.results.map(r => r.note.id === id ? { ...r, note: { ...r.note, pinned: isPinned } } : r)
        showToast(isPinned ? 'Nota fixada no topo' : 'Nota desafixada', 'info')
    } catch (e) {
        console.error('Erro ao alternar fixação:', e)
    }
}

// Cada busca recebe um token; respostas de buscas antigas são descartadas para
// que uma digitação rápida nunca exiba o resultado de uma consulta anterior.
const searchGate = createLatestRequestGate()

async function searchNotes(query: string) {
    const token = searchGate.begin()

    if (!query.trim()) {
        notesStore.results = []
        notesStore.searchActive = false
        notesStore.searchFallbackMode = false
        return
    }

    notesStore.searchActive = true

    await runAction(async () => {
        try {
            const embedding = await getEmbedding(query)
            if (!searchGate.isCurrent(token)) return

            notesStore.results = searchBySimilarity(searchCandidates(notesStore.notes), embedding, 10, 0.45, query.length)
            notesStore.searchFallbackMode = false
            notesStore.summary = ''
        } catch (embedError) {
            if (!searchGate.isCurrent(token)) return

            console.warn('Busca semântica indisponível, usando fallback por texto:', embedError)
            notesStore.searchFallbackMode = true
            const textMatches = await searchNotesText(query, 20)
            if (!searchGate.isCurrent(token)) return

            // Mesma restrição de tag do caminho semântico, para o limite de
            // resultados ser preenchido apenas por notas que serão exibidas.
            notesStore.results = searchCandidates(textMatches).map(note => ({ note, score: 0 }))
            notesStore.summary = ''
            showToast('Buscando por texto direto (embeddings indisponíveis)', 'info')
        }
    }, 'Buscando notas...')
}

function showConfirmModal(message: string, action: () => void) {
    notesStore.confirmModal.message = message
    notesStore.confirmModal.onConfirm = action
    notesStore.confirmModal.show = true
}

function closeConfirmModal() {
    notesStore.confirmModal.show = false
}

function confirmAction() {
    notesStore.confirmModal.onConfirm()
    closeConfirmModal()
}

async function removeNote(id: number) {
    showConfirmModal('Tem certeza que deseja excluir esta nota?', async () => {
        await runAction(async () => {
            // A chave de cache é derivada do conteúdo; sem ela a limpeza no
            // backend é um no-op (preferível a apagar cache ainda reutilizável).
            await deleteNote(id, await resolveEmbeddingCacheKey(notesStore.notes.find(n => n.id === id)?.content))
            notesStore.notes = notesStore.notes.filter(n => n.id !== id)
            notesStore.results = notesStore.results.filter(r => r.note.id !== id)
            showToast('Nota excluída.', 'info')
        }, 'Excluindo nota...')
    })
}

async function clearAllNotes() {
    showConfirmModal('Tem certeza que deseja excluir TODAS as notas? Esta ação não pode ser desfeita.', async () => {
        await runAction(async () => {
            await deleteAllNotes()
            notesStore.notes = []
            notesStore.results = []
            notesStore.messages = []
            resetStats()
            showToast('Todas as notas foram excluídas.', 'info')
        }, 'Excluindo todas as notas...')
    })
}

onMounted(async () => {
    await initTheme()
    await initStats()
    try {
        const savedPreference = await tauriStore.get('auto_detect_urls')
        notesStore.autoDetectUrls = savedPreference !== 'false'
    } catch {
        notesStore.autoDetectUrls = true
    }
    await loadNotes()
    // Notas que chegam pelo servidor de sync do Android (POST /memories):
    // recarrega a lista sem mexer em filtros, busca ativa ou edição em curso.
    const unlistenSync = await listen<number>('memories-updated', async (event) => {
        // Mesmo padrão das buscas: se outra ação começar no meio do reload,
        // o resultado antigo é descartado em vez de sobrescrever o mais novo.
        const token = reloadNotesGate.begin()
        let fresh = await listNotes()
        if (!reloadNotesGate.isCurrent(token)) return
        notesStore.notes = fresh

        // Capturas do navegador entram sem embedding para o ACK não depender
        // do llama-server. A interface tenta gerar os vetores pelo serviço local.
        const browserNotes = fresh.filter(note => note.source === 'browser')
        if (browserNotes.length) {
            const result = await reindexNotes(browserNotes)
            if (result.reindexed > 0) {
                fresh = await listNotes()
                if (!reloadNotesGate.isCurrent(token)) return
                notesStore.notes = fresh
            }
        }
        const count = typeof event.payload === 'number' ? event.payload : 0
        showToast(
            count > 0 ? `${count} nova(s) memória(s) recebida(s).` : 'Novas memórias recebidas.',
            'info',
        )
    })
    syncUnlisten = unlistenSync
})

onUnmounted(() => {
    syncUnlisten?.()
    syncUnlisten = null
})

async function generateSummary() {
    // displayedResults já é exatamente o que o usuário está vendo: resultados da
    // busca (já restritos à tag selecionada) ou todas as notas quando não há busca.
    await runAction(async () => {
        notesStore.summary = await summarizeResults(displayedResults.value)
    }, 'Gerando resumo...')
}

/**
 * Gera a resposta do chat.
 *
 * O RAG roda sempre e antes: as notas recuperadas são o contexto dos dois
 * caminhos. Se a pergunta pedir explicitamente uma consulta externa, as
 * ferramentas web entram como capacidade adicional; caso contrário, o modelo
 * responde apenas com as notas, como sempre.
 */
async function answerQuestion(question: string, results: SearchResult[]) {
    const webAllowed = isWebSearchRequested(question)

    if (!webAllowed) {
        return generateAnswer(question, results)
    }

    const { baseUrl, model } = await getChatConfig()
    const client = createLlamaClient({ baseUrl, defaultModel: model })

    const { answer, usedIds, metrics } = await askWithTools(question, client, {
        notesContext: buildNotesContext(results),
    })

    return { answer, usedIds, metrics }
}

async function askAI(question: string) {
    await runAction(async () => {
        notesStore.messages.push({ role: 'user', content: question })

        let retrievedResults = []
        try {
            const embedding = await getEmbedding(question)
            retrievedResults = searchBySimilarity(notesStore.notes, embedding, 10, 0.45, question.length)
        } catch {
            // Fallback textual: nenhuma similaridade foi calculada, então o score
            // é 0 — o mesmo critério do fallback da busca, em vez de um valor artificial.
            const textMatches = await searchNotesText(question, 10)
            retrievedResults = textMatches.map(note => ({ note, score: 0 }))
        }

        const { answer, usedIds, metrics } = await answerQuestion(question, retrievedResults)
        const usedSources = retrievedResults.filter(r => usedIds.includes(r.note.id))

        notesStore.messages.push({
            role: 'assistant',
            content: answer,
            usedSources,
            retrievedSources: retrievedResults,
            usedIds,
            metrics: {
                ...metrics,
                notesUsed: usedSources.length,
                toolCalls: metrics?.toolCalls ?? 0,
            },
        })
    }, 'Pensando na resposta...')
}

async function runAction(action: () => Promise<void>, message = 'Processando...') {
    notesStore.loading = true
    notesStore.loadingMessage = message
    notesStore.error = null

    try {
        await action()
    } catch (error) {
        if (typeof error === 'object' && error !== null && 'code' in error && 'message' in error) {
            notesStore.error = error as ApiErrorLike
        } else if (error instanceof Error) {
            notesStore.error = { code: 'UNKNOWN_ERROR' as const, message: error.message }
        } else {
            notesStore.error = { code: 'UNKNOWN_ERROR' as const, message: 'Erro inesperado.' }
        }
    } finally {
        notesStore.loading = false
        notesStore.loadingMessage = ''
    }
}

let reminderIntervalId: ReturnType<typeof setInterval> | null = null
const notifiedReminderIds = new Set<number>()

function checkReminders() {
    const now = new Date().getTime()
    for (const note of notesStore.notes) {
        if (!note.reminder_at) continue
        const remTime = new Date(note.reminder_at).getTime()
        // If reminder is within the last 5 minutes and not yet notified
        if (remTime <= now && now - remTime < 5 * 60 * 1000) {
            if (!notifiedReminderIds.has(note.id)) {
                notifiedReminderIds.add(note.id)
                showToast(`⏰ Lembrete: ${note.content.slice(0, 40)}...`, 'info', 5000)
                if ('Notification' in window && Notification.permission === 'granted') {
                    new Notification('⏰ Lembrete Memória Auxiliar', {
                        body: note.content,
                    })
                }
            }
        }
    }
}

function handleKeydown(event: KeyboardEvent) {
    // Quick Capture Shortcut (Ctrl + Space or Alt + N)
    if ((event.ctrlKey && event.code === 'Space') || (event.altKey && (event.key === 'n' || event.key === 'N'))) {
        event.preventDefault()
        notesStore.quickCaptureOpen = !notesStore.quickCaptureOpen
        return
    }

    // Global Shortcuts
    if (event.ctrlKey) {
        if (event.key === '1') {
            event.preventDefault()
            navigateTo('search')
        } else if (event.key === '2') {
            event.preventDefault()
            navigateTo('add')
        } else if (event.key === '3') {
            event.preventDefault()
            navigateTo('chat')
        } else if (event.key === '4') {
            event.preventDefault()
            navigateTo('insights')
        } else if (event.key === '5') {
            event.preventDefault()
            navigateTo('settings')
        } else if (event.key === 'f' || event.key === 'F') {
            event.preventDefault()
            if (notesStore.activeView !== 'search') {
                navigateTo('search')
            }
            setTimeout(() => {
                searchBoxRef.value?.focus()
            }, 50)
        } else if (event.key === 's' || event.key === 'S') {
            event.preventDefault()
            if (notesStore.activeView === 'add' && noteFormRef.value) {
                noteFormRef.value.submit()
            }
        }
    } else if (event.key === 'Escape') {
        if (notesStore.quickCaptureOpen) {
            notesStore.quickCaptureOpen = false
        } else if (notesStore.editingNote) {
            notesStore.editingNote = null
        }
    }
}

onMounted(async () => {
    await initTheme()
    await initStats()
    runAction(loadNotes)
    document.addEventListener('keydown', handleKeydown)
    reminderIntervalId = setInterval(checkReminders, 20000)
})

onUnmounted(() => {
    document.removeEventListener('keydown', handleKeydown)
    if (reminderIntervalId) clearInterval(reminderIntervalId)
})
</script>

<template>
    <component :is="isDesktop ? DesktopLayout : MobileLayout">
        <!-- TELA: PESQUISAR -->
        <div v-if="notesStore.activeView === 'search'" class="view-container">
            <SearchBox ref="searchBoxRef" @search="searchNotes" />
            <section v-if="notesStore.duplicateWarning" class="panel duplicate-panel">
                <div class="duplicate-header">
                    <h3>Memórias muito parecidas</h3>
                    <button type="button" class="secondary" @click="dismissDuplicateWarning">
                        Dispensar
                    </button>
                </div>
                <p class="duplicate-hint">
                    A nota #{{ notesStore.duplicateWarning.savedId }} ficou igual ou muito
                    parecida com {{ notesStore.duplicateWarning.notes.length }}
                    {{ notesStore.duplicateWarning.notes.length === 1 ? 'nota existente' : 'notas existentes' }}.
                    Nada foi apagado — compare e decida você mesmo.
                </p>
                <ul class="duplicate-list">
                    <li v-for="dup in notesStore.duplicateWarning.notes" :key="dup.note.id">
                        <div class="duplicate-item">
                            <span class="memory-badge">#{{ dup.note.id }}</span>
                            <span class="duplicate-content">{{ dup.note.content.slice(0, 140) }}{{ dup.note.content.length > 140 ? '…' : '' }}</span>
                        </div>
                        <div class="duplicate-actions">
                            <button type="button" class="secondary" @click="startEdit(dup.note)">Abrir</button>
                            <button type="button" class="danger" @click="removeNote(dup.note.id)">Excluir</button>
                        </div>
                    </li>
                </ul>
            </section>
            <ResultsList
                :results="displayedResults"
                @delete="removeNote"
                @edit="startEdit"
                @toggle-pin="handleTogglePin"
                @select-tag="tag => { notesStore.filters.tag = notesStore.filters.tag === tag ? null : tag }"
            />
            <section v-if="displayedResults.length" class="summary-section">
                <button type="button" class="secondary" @click="generateSummary">
                    Gerar resumo com IA
                </button>
                <p v-if="notesStore.summary" class="summary-box">{{ notesStore.summary }}</p>
            </section>
        </div>

        <!-- TELA: INCLUIR DICAS -->
        <div v-if="notesStore.activeView === 'add'" class="view-container">
            <NoteForm ref="noteFormRef" :default-detect-urls="notesStore.autoDetectUrls" :on-save="createNote" />
            <section v-if="relatedNotes.length" class="panel related-panel">
                <h3>Notas relacionadas</h3>
                <p class="related-hint">Outras memórias semanticamente próximas desta.</p>
                <ul class="related-list">
                    <li v-for="rel in relatedNotes" :key="rel.note.id" @click="startEdit(rel.note)">
                        <span class="memory-badge">#{{ rel.note.id }}</span>
                        <span class="related-content">
                            {{ rel.note.content.slice(0, 120) }}{{ rel.note.content.length > 120 ? '…' : '' }}
                        </span>
                        <span class="related-score">{{ (rel.score * 100).toFixed(0) }}%</span>
                    </li>
                </ul>
            </section>
        </div>

        <!-- TELA: RAG CHAT -->
        <div v-if="notesStore.activeView === 'chat'" class="view-container chat-view">
            <ChatPanel @ask="askAI" @edit="startEdit" @delete="removeNote" />
        </div>

        <!-- TELA: INSIGHTS & GRAFO -->
        <div v-if="notesStore.activeView === 'insights'" class="view-container">
            <InsightsView @clear-all="clearAllNotes" @edit="startEdit" />
        </div>

        <!-- TELA: CONFIGURAÇÕES -->
        <div v-if="notesStore.activeView === 'settings'" class="view-container">
            <SettingsView @notes-reloaded="loadNotes" />
        </div>
    </component>

    <!-- Quick Capture Floating Modal -->
    <QuickCaptureModal
        v-if="notesStore.quickCaptureOpen"
        :default-detect-urls="notesStore.autoDetectUrls"
        :on-save="createNote"
        @close="notesStore.quickCaptureOpen = false"
    />

    <!-- Toast Notification -->
    <Transition name="toast">
        <div v-if="notesStore.toast.show" :class="['toast-notification', notesStore.toast.type]">
            <span class="toast-icon">
                {{ notesStore.toast.type === 'success' ? '✓' : notesStore.toast.type === 'error' ? '✗' : 'ℹ️' }}
            </span>
            <span>{{ notesStore.toast.message }}</span>
        </div>
    </Transition>

    <!-- Modal de Confirmação -->
    <div v-if="notesStore.confirmModal.show" class="modal-overlay" @click="closeConfirmModal">
        <div class="modal-content" @click.stop>
            <h3>Confirmar Ação</h3>
            <p>{{ notesStore.confirmModal.message }}</p>
            <div class="modal-actions">
                <button class="secondary" @click="closeConfirmModal">Cancelar</button>
                <button @click="confirmAction">Confirmar</button>
            </div>
        </div>
    </div>

    <!-- Toolbar DEV (só em dev) -->
    <DeviceToolbar v-if="isDev" />
</template>

<style scoped>
/* Toast Notification */
.toast-notification {
    position: fixed;
    top: 24px;
    right: 24px;
    padding: 12px 20px;
    border-radius: 10px;
    font-size: 0.9rem;
    font-weight: 600;
    display: flex;
    align-items: center;
    gap: 10px;
    z-index: 9999;
    box-shadow: 0 10px 25px rgba(0, 0, 0, 0.4);
    backdrop-filter: blur(8px);
}

.toast-notification.success {
    background: rgba(16, 185, 129, 0.9);
    color: white;
    border: 1px solid #10b981;
}

.toast-notification.error {
    background: rgba(239, 68, 68, 0.9);
    color: white;
    border: 1px solid #ef4444;
}

.toast-notification.info {
    background: rgba(56, 189, 248, 0.9);
    color: #0f172a;
    border: 1px solid #38bdf8;
}

.toast-enter-active, .toast-leave-active {
    transition: all 0.3s cubic-bezier(0.16, 1, 0.3, 1);
}

.toast-enter-from, .toast-leave-to {
    opacity: 0;
    transform: translateY(-20px) scale(0.95);
}

/* ── Memórias quase duplicadas ── */
.duplicate-panel {
    border-color: rgba(245, 158, 11, 0.35);
}

.duplicate-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    margin-bottom: 6px;
}

.duplicate-header h3,
.related-panel h3 {
    margin: 0;
    font-size: 0.95rem;
}

.duplicate-hint,
.related-hint {
    font-size: 0.8rem;
    color: var(--text-secondary);
    margin: 0 0 10px;
}

.duplicate-list,
.related-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 8px;
}

.duplicate-list li {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 8px 10px;
    border: 1px solid rgba(245, 158, 11, 0.3);
    background: rgba(245, 158, 11, 0.07);
    border-radius: 8px;
    flex-wrap: wrap;
}

.duplicate-item {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
}

.duplicate-content,
.related-content {
    font-size: 0.82rem;
    color: var(--text-primary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
}

.duplicate-actions {
    display: flex;
    gap: 6px;
    flex-shrink: 0;
}

.duplicate-actions button {
    font-size: 0.72rem;
    padding: 3px 10px;
    border-radius: 6px;
    cursor: pointer;
    background: rgba(255, 255, 255, 0.06);
    border: 1px solid var(--border);
    color: var(--text-primary);
}

.duplicate-actions button.danger {
    color: #ef4444;
    border-color: rgba(239, 68, 68, 0.3);
}

/* ── Notas relacionadas ── */
.related-panel {
    margin-top: 14px;
}

.related-list li {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 8px 10px;
    border: 1px solid var(--border);
    border-radius: 8px;
    cursor: pointer;
    transition: background 0.15s;
}

.related-list li:hover {
    background: rgba(255, 255, 255, 0.05);
}

.related-score {
    margin-left: auto;
    font-size: 0.72rem;
    color: var(--accent);
    flex-shrink: 0;
}
</style>