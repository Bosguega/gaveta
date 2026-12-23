import type { NoteUrlInput } from '../types';

export interface PreparedCapture {
  content: string;
  tags: string;
  urls: NoteUrlInput[];
  error: string | null;
}

function normalizeUrl(value: string): string | null {
  const candidate = value.trim();
  if (!candidate) return null;

  try {
    const parsed = new URL(candidate);
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') return null;
    return parsed.toString();
  } catch {
    return null;
  }
}

function cleanDetectedUrl(value: string): string {
  return value.replace(/[.,!?;:]+$/g, '').replace(/[)\]}]+$/g, '');
}

/**
 * Normaliza todas as entradas de captura antes de tocar no banco.
 * URLs extraídas deixam o conteúdo principal e viram referências separadas.
 */
export function prepareCapture(
  rawContent: string,
  rawTags = '',
  detectUrls = true,
  explicitUrlsText = '',
): PreparedCapture {
  let content = rawContent.trim();
  const urls: NoteUrlInput[] = [];
  const addUrl = (value: string, title?: string): boolean => {
    const normalized = normalizeUrl(value);
    if (!normalized) return false;
    const cleanTitle = title?.trim();
    const existing = urls.find((item) => item.url === normalized);
    if (!existing) {
      urls.push({ url: normalized, ...(cleanTitle ? { title: cleanTitle } : {}) });
    } else if (cleanTitle && !existing.title) {
      existing.title = cleanTitle;
    }
    return true;
  };

  for (const line of explicitUrlsText.split(/\r?\n/)) {
    const value = line.trim();
    if (!value) continue;
    const separator = value.indexOf('|');
    const url = separator >= 0 ? value.slice(0, separator).trim() : value;
    const title = separator >= 0 ? value.slice(separator + 1).trim() : undefined;
    if (!addUrl(url, title)) {
      return { content, tags: rawTags, urls: [], error: `URL inválida: ${url}` };
    }
  }

  if (detectUrls) {
    content = content.replace(/https?:\/\/[^\s<>"'\x60]+/gi, (match) => {
      const candidate = cleanDetectedUrl(match);
      return candidate && addUrl(candidate) ? ' ' : match;
    });
    // Evita deixar um link Markdown vazio depois de retirar a URL.
    content = content.replace(/\[([^\]]*)\]\(\s*\)/g, '$1');
    content = content.replace(/[ \t]{2,}/g, ' ').replace(/[ \t]+\n/g, '\n').replace(/\n{3,}/g, '\n\n').trim();
    content = content.replace(/\s+(?:e|and|or)\s*$/i, '').trim();
  }

  const hashtagSource = rawContent.replace(/https?:\/\/[^\s<>"'\x60]+/gi, ' ');
  const hashtagMatches = hashtagSource.match(/#[\wÀ-ÿ-]+/g) ?? [];
  const manualTags = rawTags.split(',').map((tag) => tag.trim().toLowerCase()).filter(Boolean);
  const automaticTags = hashtagMatches.map((tag) => tag.slice(1).toLowerCase());
  const tags = [...new Set([...manualTags, ...automaticTags])].join(', ');

  if (!content && urls.length) {
    try {
      content = `Referência: ${new URL(urls[0].url).hostname}`;
    } catch {
      content = 'Referência web';
    }
  }

  const error = !content
    ? 'A memória não pode ficar vazia.'
    : content.length < 3
      ? 'A memória deve ter pelo menos 3 caracteres.'
      : content.length > 5000
        ? 'A memória deve ter no máximo 5000 caracteres.'
        : null;

  return { content, tags, urls, error };
}
