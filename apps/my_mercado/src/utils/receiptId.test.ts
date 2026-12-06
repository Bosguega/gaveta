import { describe, expect, it } from "vitest";
import {
  generateGalleryReceiptId,
  generateTextReceiptId,
  matchReceiptsByContent,
  findContentMatch,
} from "./receiptId";
import type { Receipt } from "../types/domain";

describe("generateGalleryReceiptId", () => {
  const establishment = "MERCADO EXEMPLO";
  const date = "10/09/2026 14:30:00";
  const items = [
    { name: "CAFE 500G", total: 20 },
    { name: "ARROZ 5KG", total: 24.9 },
  ];

  it("é estável para a mesma nota (re-escaneamento da mesma imagem)", async () => {
    const id1 = await generateGalleryReceiptId(establishment, date, items);
    const id2 = await generateGalleryReceiptId(establishment, date, [
      { name: "CAFE 500G", total: 20 },
      { name: "ARROZ 5KG", total: 24.9 },
    ]);
    expect(id1).toBe(id2);
    expect(id1.startsWith("img-")).toBe(true);
  });

  it("gera IDs diferentes para notas diferentes (data distinta)", async () => {
    const id1 = await generateGalleryReceiptId(establishment, date, items);
    const id2 = await generateGalleryReceiptId(establishment, "10/09/2026 18:30:00", items);
    expect(id1).not.toBe(id2);
  });

  it("gera IDs diferentes para estabelecimentos distintos", async () => {
    const id1 = await generateGalleryReceiptId("MERCADO A", date, items);
    const id2 = await generateGalleryReceiptId("MERCADO B", date, items);
    expect(id1).not.toBe(id2);
  });

  it("gera IDs diferentes quando os itens/totais diferem", async () => {
    const id1 = await generateGalleryReceiptId(establishment, date, items);
    const id2 = await generateGalleryReceiptId(establishment, date, [
      { name: "CAFE 500G", total: 20 },
      { name: "ARROZ 5KG", total: 25.5 },
    ]);
    expect(id1).not.toBe(id2);
  });
});

describe("generateTextReceiptId", () => {
  const establishment = "MERCADO EXEMPLO";
  const date = "10/09/2026 14:30:00";
  const items = [
    { name: "CAFE 500G", total: 20 },
    { name: "ARROZ 5KG", total: 24.9 },
  ];

  it("é estável para o mesmo texto (mesmo estabelecimento, data e itens)", async () => {
    const id1 = await generateTextReceiptId(establishment, date, items);
    const id2 = await generateTextReceiptId(establishment, date, [
      { name: "CAFE 500G", total: 20 },
      { name: "ARROZ 5KG", total: 24.9 },
    ]);
    expect(id1).toBe(id2);
    expect(id1.startsWith("text-")).toBe(true);
  });

  it("gera IDs diferentes para notas diferentes (data distinta)", async () => {
    const id1 = await generateTextReceiptId(establishment, date, items);
    const id2 = await generateTextReceiptId(
      establishment,
      "10/09/2026 18:30:00",
      items,
    );
    expect(id1).not.toBe(id2);
  });

  it("gera IDs diferentes para estabelecimentos distintos", async () => {
    const id1 = await generateTextReceiptId("MERCADO A", date, items);
    const id2 = await generateTextReceiptId("MERCADO B", date, items);
    expect(id1).not.toBe(id2);
  });

  it("gera IDs diferentes quando os itens/totais diferem", async () => {
    const id1 = await generateTextReceiptId(establishment, date, items);
    const id2 = await generateTextReceiptId(establishment, date, [
      { name: "CAFE 500G", total: 20 },
      { name: "ARROZ 5KG", total: 25.5 },
    ]);
    expect(id1).not.toBe(id2);
  });
});

describe("matchReceiptsByContent (cruzamento entre fontes)", () => {
  const baseGallery: Receipt = {
    id: "img-abc",
    establishment: "Supermercado Exemplo LTDA",
    date: "10/09/2026 14:30:00",
    source: "gallery",
    items: [
      { name: "Café 500g", quantity: 1, price: 20, total: 20 },
      { name: "Arroz 5kg", quantity: 1, price: 24.9, total: 24.9 },
    ],
  };

  const existingQr: Receipt = {
    id: "chave-sefaz-123",
    establishment: "SUPERMERCADO EXEMPLO LTDA",
    date: "10/09/2026 14:31:00",
    items: [
      { name: "CAFE 500G", quantity: 1, price: 20, total: 20 },
      { name: "ARROZ 5KG", quantity: 1, price: 24.9, total: 24.9 },
    ],
  };

  it("corresponde exatamente apesar de fonte/caixa/acentos diferentes", () => {
    expect(matchReceiptsByContent(baseGallery, existingQr)).toBe("exact");
  });

  it("não corresponde quando o estabelecimento difere", () => {
    const other = { ...existingQr, establishment: "OUTRO MERCADO" };
    expect(matchReceiptsByContent(baseGallery, other)).toBeNull();
  });

  it("não corresponde quando o total está fora da tolerância", () => {
    const other = {
      ...existingQr,
      items: [{ name: "CAFE 500G", quantity: 1, price: 99, total: 99 }],
    };
    expect(matchReceiptsByContent(baseGallery, other)).toBeNull();
  });

  it("aceita total dentro da tolerância de R$ 0,02", () => {
    const other = {
      ...existingQr,
      items: [
        { name: "CAFE 500G", quantity: 1, price: 20, total: 20.01 },
        { name: "ARROZ 5KG", quantity: 1, price: 24.9, total: 24.9 },
      ],
    };
    // total = 44,91 vs 44,90 -> dif 0,01 <= 0,02
    expect(matchReceiptsByContent(baseGallery, other)).toBe("exact");
  });


  it("não classifica como exata uma compra com mesma loja/data/total, mas itens sem correspondência", () => {
    const otherItems = {
      ...existingQr,
      items: [
        { name: "LEITE INTEGRAL", quantity: 1, price: 20, total: 20 },
        { name: "PÃO FRANCÊS", quantity: 1, price: 24.9, total: 24.9 },
      ],
    };
    // Mesmo total e quantidade de itens ainda pode ser coincidência.
    // O resultado deve pedir confirmação, nunca afirmar duplicidade exata.
    expect(matchReceiptsByContent(baseGallery, otherItems)).toBe("probable");
  });

  it("compara o total cheio impresso mesmo quando há paid_price", () => {
    const withDiscount = {
      ...baseGallery,
      items: [
        { name: "Café 500g", quantity: 1, price: 20, paid_price: 15, total: 20 },
        { name: "Arroz 5kg", quantity: 1, price: 24.9, total: 24.9 },
      ],
    };
    expect(matchReceiptsByContent(withDiscount, existingQr)).toBe("exact");
  });

  it("usa preço cheio como fallback quando o total não existe em notas antigas", () => {
    const legacyWithDiscount = {
      ...baseGallery,
      items: [
        { name: "Café 500g", quantity: 1, price: 20, paid_price: 15 },
        { name: "Arroz 5kg", quantity: 1, price: 24.9 },
      ],
    };
    expect(matchReceiptsByContent(legacyWithDiscount, existingQr)).toBe("exact");
  });

  it("considera 00:00:00 como horário desconhecido e pede confirmação", () => {
    const candidateNoTime = { ...baseGallery, date: "10/09/2026 00:00:00" };
    expect(matchReceiptsByContent(candidateNoTime, existingQr)).toBe("probable");
  });

  it("não considera compras em dias diferentes como duplicatas prováveis", () => {
    const candidateNoTime = { ...baseGallery, date: "10/09/2026 00:00:00" };
    const nextDay = { ...existingQr, date: "11/09/2026 00:00:00" };
    expect(matchReceiptsByContent(candidateNoTime, nextDay)).toBeNull();
  });

  it("não confunde duas compras iguais feitas em horários diferentes no mesmo dia", () => {
    const other = {
      ...existingQr,
      date: "10/09/2026 20:00:00",
    };
    expect(matchReceiptsByContent(baseGallery, other)).toBeNull();
  });

  it("aceita pequena diferença de horário dentro da tolerância", () => {
    const nearby = { ...existingQr, date: "10/09/2026 14:34:00" };
    expect(matchReceiptsByContent(baseGallery, nearby)).toBe("exact");
  });

  it("rejeita diferença de horário acima da tolerância", () => {
    const outsideWindow = { ...existingQr, date: "10/09/2026 14:36:00" };
    expect(matchReceiptsByContent(baseGallery, outsideWindow)).toBeNull();
  });

  it("não cruza fontes por conteúdo quando alguma data é inválida ou ausente", () => {
    const withoutDate = { ...existingQr, date: "" };
    expect(matchReceiptsByContent(baseGallery, withoutDate)).toBeNull();
  });

  it("trata notas sem horário como possíveis duplicatas, não como exatas", () => {
    const candidateNoTime = { ...baseGallery, date: "10/09/2026 00:00:00" };
    const existingNoTime = { ...existingQr, date: "10/09/2026 00:00:00" };
    expect(matchReceiptsByContent(candidateNoTime, existingNoTime)).toBe("probable");
  });

  it("rejeita datas impossíveis em vez de normalizá-las", () => {
    const invalidDate = { ...existingQr, date: "31/02/2026 14:31:00" };
    expect(matchReceiptsByContent(baseGallery, invalidDate)).toBeNull();
  });

  it("não corresponde apenas por total igual sem evidências (estabelecimento igual, itens totalmente distintos e data distante)", () => {
    const candidate: Receipt = {
      id: "img-x",
      establishment: "MERCADO A",
      date: "01/01/2026 10:00:00",
      items: [{ name: "ITEM UM", quantity: 1, price: 10, total: 10 }],
    };
    const existing: Receipt = {
      id: "qr-y",
      establishment: "MERCADO A",
      date: "05/06/2026 22:00:00", // muito distante
      items: [{ name: "ITEM DOIS", quantity: 1, price: 10, total: 10 }], // mesmo total, 1 item
    };
    // Mesmo total e quantidade não superam a incompatibilidade de data.
    expect(matchReceiptsByContent(candidate, existing)).toBeNull();
  });

  it("findContentMatch prioriza exact sobre probable", () => {
    const probableOne = {
      ...existingQr,
      id: "qr-prob",
      date: "10/09/2026 14:32:00",
      items: [
        { name: "LEITE INTEGRAL", quantity: 1, price: 20, total: 20 },
        { name: "PÃO FRANCÊS", quantity: 1, price: 24.9, total: 24.9 },
      ],
    };
    const exactOne = { ...existingQr, id: "qr-exact", date: "10/09/2026 14:31:00" };
    const result = findContentMatch(baseGallery, [probableOne, exactOne]);
    expect(result?.level).toBe("exact");
    expect(result?.receipt.id).toBe("qr-exact");
  });

  it("findContentMatch ignora o próprio candidato por id", () => {
    const result = findContentMatch(baseGallery, [baseGallery, existingQr]);
    expect(result?.receipt.id).toBe("chave-sefaz-123");
  });
});
