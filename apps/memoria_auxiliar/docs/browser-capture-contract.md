# Contrato de captura do navegador

Este documento descreve o endpoint local preparado para a futura extensão Chromium. A extensão ainda não faz parte desta fase.

## Endpoint

- Método: `POST`
- URL padrão: `http://127.0.0.1:32173/capture` (usa a mesma porta configurada para a sincronização; se `sync_port` for alterada, a extensão deve usar essa porta).
- Autenticação: `Authorization: Bearer <browser_capture_token>`
- O aplicativo Memória Auxiliar precisa estar aberto.
- O endpoint aceita somente conexões cujo IP remoto seja loopback. O listener continua compartilhado com a sincronização Android, mas a rota do navegador não aceita conexões da rede local.

O token do navegador é gerado e persistido separadamente do token Android. A interface Tauri pode obtê-lo pelo comando `get_browser_capture_token`; ele não deve ser reutilizado pela sincronização Android.

## Corpo JSON

```json
{
  "client_id": "550e8400-e29b-41d4-a716-446655440000",
  "content": "Resumo ou anotação opcional",
  "source_title": "Título da página",
  "tags": "leitura, pesquisa",
  "urls": [
    {
      "url": "https://example.com/artigo",
      "title": "Título da página"
    }
  ]
}
```

- `client_id`: UUID obrigatório; reenvios com o mesmo valor são idempotentes.
- `content`: texto da memória. Se estiver vazio, o título da página é usado.
- `source_title`: título opcional da página; também preenche o título da única URL quando necessário.
- `tags`: tags opcionais separadas por vírgula.
- `urls`: ao menos uma URL HTTP ou HTTPS. Cada referência pode ter título opcional.

O conteúdo deve ter entre 3 e 5.000 caracteres. O servidor grava a origem como `browser`; o cliente não pode escolher esse campo.

## Resposta

Sucesso:

```json
{
  "accepted": true,
  "note_id": 123
}
```

O mesmo `client_id` reenviado retorna o mesmo `note_id`, sem criar outra nota. A resposta de sucesso só é enviada depois que nota e referências foram confirmadas no SQLite.

## CORS e segurança

- `OPTIONS /capture` responde ao preflight com os cabeçalhos necessários para `Authorization`, `Content-Type` e Private Network Access.
- O preflight e o POST só são aceitos quando o peer é loopback.
- A rota exige o token exclusivo do navegador.
- O token Android não autoriza `/capture`, e o token do navegador não autoriza `/memories`.
- O servidor continua usando HTTP local, sem TLS. A proteção desta rota depende da restrição loopback e do segredo do token.

## Embeddings e atualização da interface

O endpoint não espera o servidor de embeddings para confirmar a captura. Ele grava a memória com embedding vazio, emite `memories-updated` após o commit e o app tenta gerar o embedding localmente. Se o serviço estiver indisponível, a memória continua salva e poderá ser reindexada depois.

A rota Android existente `POST /memories`, seu token, payload e comportamento idempotente permanecem inalterados.
