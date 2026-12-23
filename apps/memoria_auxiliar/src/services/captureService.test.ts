import { describe, expect, it } from 'vitest';
import { prepareCapture } from './captureService';

describe('prepareCapture', () => {
  it('separa URLs do texto e preserva múltiplas referências', () => {
    const result = prepareCapture(
      'Ler documentação e comparar com https://example.com/docs e https://example.org/guide.',
      'Trabalho',
    );

    expect(result.error).toBeNull();
    expect(result.content).toBe('Ler documentação e comparar com');
    expect(result.urls.map((item) => item.url)).toEqual([
      'https://example.com/docs',
      'https://example.org/guide',
    ]);
    expect(result.tags).toBe('trabalho');
  });

  it('deduplica URLs e extrai hashtags no mesmo processo', () => {
    const result = prepareCapture(
      'Revisar #Projeto em https://example.com e novamente https://example.com',
      'IDEIA, projeto',
    );

    expect(result.urls).toHaveLength(1);
    expect(result.tags).toBe('ideia, projeto');
  });

  it('mantém URLs no conteúdo quando a detecção automática está desligada', () => {
    const result = prepareCapture('Consultar https://example.com amanhã', '', false);

    expect(result.content).toBe('Consultar https://example.com amanhã');
    expect(result.urls).toEqual([]);
  });

  it('aceita referências digitadas manualmente mesmo com detecção automática desligada', () => {
    const result = prepareCapture('Ler depois', '', false, 'https://example.com');

    expect(result.urls).toEqual([{ url: 'https://example.com/' }]);
  });

  it('preserva título opcional das referências manuais', () => {
    const result = prepareCapture('Ler depois', '', false, 'https://example.com/artigo | Artigo importante');

    expect(result.urls).toEqual([{ url: 'https://example.com/artigo', title: 'Artigo importante' }]);
  });

  it('rejeita URL manual que não seja HTTP ou HTTPS', () => {
    const result = prepareCapture('Abrir arquivo depois', '', true, 'file:///C:/arquivo.pdf');

    expect(result.error).toContain('URL inválida');
  });

  it('permite captura composta apenas por URL sem deixar conteúdo vazio', () => {
    const result = prepareCapture('https://example.com');

    expect(result.error).toBeNull();
    expect(result.content).toBe('Referência: example.com');
    expect(result.urls).toHaveLength(1);
  });
});
