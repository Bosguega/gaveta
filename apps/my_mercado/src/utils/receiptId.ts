import { toStoreSlug } from './stringUtils';
import { normalizeManualDate } from './date';
import type { Receipt, ReceiptItem } from '../types/domain';

const USER_SCOPE_SEPARATOR = '__u_';

function normalizeReceiptId(rawId: string | number | null | undefined): string {
  const value = `${rawId ?? ''}`.trim();
  return value || Date.now().toString();
}

export function toUserScopedReceiptId(
  rawId: string | number | null | undefined,
  userId: string | null | undefined,
): string {
  const baseId = normalizeReceiptId(rawId);
  if (!userId) return baseId;

  const suffix = `${USER_SCOPE_SEPARATOR}${userId}`;
  if (baseId.endsWith(suffix)) return baseId;
  return `${baseId}${suffix}`;
}

export function getReceiptIdCandidates(
  rawId: string | number | null | undefined,
  userId: string | null | undefined,
): string[] {
  const baseId = normalizeReceiptId(rawId);
  const scopedId = toUserScopedReceiptId(baseId, userId);
  return [...new Set([scopedId, baseId])];
}

/**
 * Gera um ID único para receipt manual
 */
export function generateManualReceiptId(establishment: string, dateStr: string): string {
  const randomSuffix = (globalThis.crypto?.randomUUID?.() ||
    `${Date.now()}_${Math.random().toString(16).slice(2)}`).replace(/-/g, '').slice(0, 12);

  return `manual_${normalizeManualDate(dateStr)}_${toStoreSlug(establishment)}_${randomSuffix}`;
}

/**
 * Hash SHA-256 hexadecimal (16 chars) de uma string.
 * Usa Web Crypto quando disponível (browser e Node modernos).
 */
async function sha256Hex16(input: string): Promise<string> {
  const encoder = new TextEncoder();
  const data = encoder.encode(input);

  const subtle = globalThis.crypto?.subtle;
  if (subtle) {
    const hashBuffer = await subtle.digest('SHA-256', data);
    return Array.from(new Uint8Array(hashBuffer))
      .map((b) => b.toString(16).padStart(2, '0'))
      .join('')
      .slice(0, 16);
  }

  // Fallback determinístico simples (FNV-1a 64-bit-ish) para ambientes sem
  // Web Crypto. Mantém a propriedade de estabilidade/diferença exigida nos testes.
  let h1 = 0x811c9dc5;
  let h2 = 0x01000193;
  for (let i = 0; i < input.length; i++) {
    const c = input.charCodeAt(i);
    h1 = Math.imul(h1 ^ c, 0x01000193) >>> 0;
    h2 = Math.imul(h2 + c + i, 0x85ebca6b) >>> 0;
  }
  return (h1.toString(16).padStart(8, '0') + h2.toString(16).padStart(8, '0')).slice(0, 16);
}

/**
 * Gera um ID determinístico para uma nota extraída pela galeria, reutilizando a
 * mesma receita de fingerprint do parser de NFC-e (establishment + date +
 * name:total de cada item). Assim, re-extrair a mesma imagem produz o mesmo ID
 * e a detecção de duplicidade funciona como nos demais fluxos.
 */
export async function generateGalleryReceiptId(
  establishment: string,
  date: string,
  items: Array<Pick<ReceiptItem, 'name' | 'total'>>,
): Promise<string> {
  const fingerprint = [
    establishment,
    date,
    ...items.map((i) => `${i.name}:${i.total ?? ''}`),
  ].join('|');

  const hash = await sha256Hex16(fingerprint);
  return `img-${hash}`;
}

/**
 * Gera um ID determinístico para uma nota extraída por texto colado,
 * reutilizando a mesma receita de fingerprint (establishment + date +
 * name:total de cada item). Assim, colar o mesmo texto produz o mesmo ID
 * e a detecção de duplicidade funciona como nos demais fluxos.
 */
export async function generateTextReceiptId(
  establishment: string,
  date: string,
  items: Array<Pick<ReceiptItem, 'name' | 'total'>>,
): Promise<string> {
  const fingerprint = [
    establishment,
    date,
    ...items.map((i) => `${i.name}:${i.total ?? ''}`),
  ].join('|');

  const hash = await sha256Hex16(fingerprint);
  return `text-${hash}`;
}

// ==============================
// Correspondência por conteúdo (cruzamento entre fontes)
// ==============================

export const TOTAL_TOLERANCE = 0.02;
export const DATE_WINDOW_MS = 5 * 60 * 1000; // 5 minutos

export interface ContentMatchOptions {
  /** Tolerância absoluta no total da nota (padrão: R$ 0,02). */
  totalTolerance?: number;
  /** Janela de tempo considerada "sinal forte" na data (padrão: 5 min). */
  dateWindowMs?: number;
}

function normalizeMatchKey(value: string | null | undefined): string {
  return (value || '')
    .normalize('NFD')
    .replace(/[\u0300-\u036f]/g, '')
    .toUpperCase()
    .replace(/[^A-Z0-9\s]/g, '')
    .replace(/\s+/g, ' ')
    .trim();
}

function hasTimeComponent(dateStr: string): boolean {
  const match = (dateStr || '').match(/\s+(\d{2}):(\d{2})(?::(\d{2}))?/);
  if (!match) return false;
  // 00:00:00 é o marcador usado pelo app quando a hora não foi identificada.
  return match[1] !== '00' || match[2] !== '00' || (match[3] ?? '00') !== '00';
}

/** Converte uma data BR (DD/MM/AAAA HH:mm:ss) para epoch ms. */
function parseBrDateToMs(dateStr: string): number | null {
  const match = (dateStr || '').match(
    /^(\d{2})\/(\d{2})\/(\d{4})(?:\s+(\d{2}):(\d{2})(?::(\d{2}))?)?/,
  );
  if (!match) return null;
  const [, dd, mm, yyyy, hh, min, ss] = match;
  const year = Number(yyyy);
  const month = Number(mm);
  const day = Number(dd);
  const hour = Number(hh || '0');
  const minute = Number(min || '0');
  const second = Number(ss || '0');
  const d = new Date(year, month - 1, day, hour, minute, second);

  // Date() normaliza datas impossíveis (ex.: 31/02); rejeitá-las evita
  // transformar uma leitura incorreta em uma data aparentemente válida.
  if (
    d.getFullYear() !== year ||
    d.getMonth() !== month - 1 ||
    d.getDate() !== day ||
    hour > 23 ||
    minute > 59 ||
    second > 59
  ) return null;

  return d.getTime();
}

/** Total cheio da nota, sem aplicar descontos unitários. */
function receiptTotal(receipt: Receipt): number {
  return (receipt.items || []).reduce((sum, item) => {
    const qty = item.quantity ?? 1;
    // "total" representa o total cheio impresso na linha da nota.
    // paid_price é o valor unitário pago após desconto e não deve substituir
    // esse total ao comparar notas vindas de fontes diferentes.
    if (item.total !== undefined && item.total !== null) return sum + item.total;
    // Sem total impresso, usa o preço unitário cheio; paid_price representa
    // o valor após desconto e não pode reduzir o total usado na comparação.
    return sum + (item.price || 0) * qty;
  }, 0);
}

/**
 * Verifica se duas notas são "equivalentes" por conteúdo (cruzamento entre
 * fontes, ex.: QR ↔ galeria). Usa estabelecimento normalizado + data + total
 * como critérios principais, com quantidade e nomes de itens como evidências
 * adicionais. NÃO exige igualdade de quantidade de itens.
 *
 * Retorna:
 * - "exact": estabelecimento + total + item em comum, com os dois horários
 *   conhecidos e dentro da tolerância.
 * - "probable": mesmo dia, mas falta horário em alguma fonte, ou há evidências
 *   incompletas de conteúdo; exige confirmação antes de substituir.
 * - null: datas incompatíveis/indisponíveis ou sem correspondência confiável.
 */
export function matchReceiptsByContent(
  candidate: Receipt,
  existing: Receipt,
  options: ContentMatchOptions = {},
): 'exact' | 'probable' | null {
  const totalTolerance = options.totalTolerance ?? TOTAL_TOLERANCE;
  const dateWindowMs = options.dateWindowMs ?? DATE_WINDOW_MS;

  const candidateKey = normalizeMatchKey(candidate.establishment);
  const existingKey = normalizeMatchKey(existing.establishment);
  if (!candidateKey || candidateKey !== existingKey) return null;

  const candidateTotal = receiptTotal(candidate);
  const existingTotal = receiptTotal(existing);
  const totalMatches = Math.abs(candidateTotal - existingTotal) <= totalTolerance;

  const candidateMs = parseBrDateToMs(candidate.date);
  const existingMs = parseBrDateToMs(existing.date);

  // Sem duas datas válidas não há base segura para cruzar fontes por conteúdo.
  // A reimportação da mesma NFC-e continua coberta pela correspondência por ID.
  if (candidateMs === null || existingMs === null) return null;

  const candidateDate = new Date(candidateMs);
  const existingDate = new Date(existingMs);
  const sameCalendarDay =
    candidateDate.getFullYear() === existingDate.getFullYear() &&
    candidateDate.getMonth() === existingDate.getMonth() &&
    candidateDate.getDate() === existingDate.getDate();

  // Compras recorrentes em dias diferentes nunca são duplicatas por conteúdo.
  if (!sameCalendarDay) return null;

  const candidateHasTime = hasTimeComponent(candidate.date);
  const existingHasTime = hasTimeComponent(existing.date);
  const bothTimesKnown = candidateHasTime && existingHasTime;
  const diff = Math.abs(candidateMs - existingMs);

  // Quando os dois horários são conhecidos, exigimos proximidade real.
  // Isso evita confundir duas compras iguais feitas em momentos diferentes
  // do mesmo dia. Se faltar algum horário, o resultado será apenas provável
  // e exigirá confirmação antes de substituir a nota.
  if (bothTimesKnown && diff > dateWindowMs) return null;

  // Evidências adicionais: quantidade de itens e nomes normalizados.
  const candidateNames = new Set(
    (candidate.items || []).map((i) => normalizeMatchKey(i.normalized_name || i.name)).filter(Boolean),
  );
  const existingNames = new Set(
    (existing.items || []).map((i) => normalizeMatchKey(i.normalized_name || i.name)).filter(Boolean),
  );
  const sharedNames = [...candidateNames].filter((n) => existingNames.has(n)).length;
  const nameEvidence = sharedNames > 0;
  const sameItemCount = (candidate.items || []).length === (existing.items || []).length;

  // Correspondência exata exige também algum item em comum.
  // Estabelecimento + data + total, isoladamente, pode coincidir em compras distintas.
  if (totalMatches && bothTimesKnown && nameEvidence) return 'exact';

  // Total igual nunca é prova única — exigimos evidência adicional.
  if (totalMatches && (nameEvidence || sameItemCount)) return 'probable';

  return null;
}

/**
 * Encontra a melhor correspondência por conteúdo entre o candidato e a lista de
 * receipts existentes. Ignora o próprio candidato (por id). Prioriza "exact"
 * sobre "probable".
 */
export function findContentMatch(
  candidate: Receipt,
  existingReceipts: Receipt[],
  options: ContentMatchOptions = {},
): { receipt: Receipt; level: 'exact' | 'probable' } | null {
  let probable: { receipt: Receipt; level: 'probable' } | null = null;

  for (const existing of existingReceipts) {
    if (!existing) continue;
    if (existing.id && candidate.id && existing.id === candidate.id) continue;

    const level = matchReceiptsByContent(candidate, existing, options);
    if (level === 'exact') return { receipt: existing, level };
    if (level === 'probable' && !probable) probable = { receipt: existing, level };
  }

  return probable;
}
