import { useCallback, useMemo, useRef } from "react";
import { notify } from "../../utils/notifications";
import { logger } from "../../utils/logger";
import { normalizeKey } from "../../utils/normalize";
import { useReceiptScanner } from "../../hooks/useReceiptScanner";
import { useProductSuggestions } from "../../hooks/useProductSuggestions";
import { useImageQrScanner } from "../../hooks/useImageQrScanner";
import { useReceiptsSessionStore } from "../../stores/useReceiptsSessionStore";
import { useUiStore } from "../../stores/useUiStore";
import { useScannerStore } from "../../stores/useScannerStore";
import { useSaveReceipt } from "../../hooks/queries/useReceiptsQuery";
import { updateDictionary } from "../../services";
import { useEstablishmentDictionaryQuery, useUpsertEstablishmentDictionaryEntry } from "../../hooks/queries/useEstablishmentDictionaryQuery";
import { IdleScreen } from "./screens/IdleScreen";
import { LoadingScreen } from "./screens/LoadingScreen";
import { ResultScreen } from "./screens/ResultScreen";
import { ManualReceiptForm } from "./forms/ManualReceiptForm";
import { DuplicateModal } from "./modals/DuplicateModal";
import type { Receipt, ReceiptItem } from "../../types/domain";
import type { SaveReceiptResponse } from "../../types/scanner";

function ScannerTab() {
  const saveReceiptMutation = useSaveReceipt();
  const { decodeQRFromImage } = useImageQrScanner();
  const sessionUserId = useReceiptsSessionStore((state) => state.sessionUserId);
  const tab = useUiStore((state) => state.tab);
  const loadingStep = useScannerStore((state) => state.loadingStep);
  const isSaving = useScannerStore((state) => state.isSaving);
  const setCurrentReceipt = useScannerStore((state) => state.setCurrentReceipt);
  const setDuplicateReceipt = useScannerStore((state) => state.setDuplicateReceipt);
  const duplicateMatchLevel = useScannerStore((state) => state.duplicateMatchLevel);
  const duplicateExistingReceipt = useScannerStore((state) => state.duplicateExistingReceipt);
  const setDuplicateExistingReceipt = useScannerStore((state) => state.setDuplicateExistingReceipt);
  const { data: establishmentEntries = [] } = useEstablishmentDictionaryQuery();
  const upsertEstablishment = useUpsertEstablishmentDictionaryEntry();
  const establishmentKeys = useRef(new Set(establishmentEntries.map((e) => normalizeKey(e.establishment))));

  // Atualiza conjunto de chaves quando entradas mudarem
  if (establishmentEntries.length > 0 && establishmentEntries.some((e) => !establishmentKeys.current.has(normalizeKey(e.establishment)))) {
    establishmentKeys.current = new Set(establishmentEntries.map((e) => normalizeKey(e.establishment)));
  }

  // Lista de estabelecimentos conhecidos para o seletor — mostra nome fantasia
  const establishmentOptions = useMemo(
    () =>
      establishmentEntries
        .map((e) => ({
          value: e.establishment,
          label: e.nome_fantasia || e.establishment,
        }))
        .sort((a, b) => a.label.localeCompare(b.label, "pt-BR")),
    [establishmentEntries],
  );

  // Wrapper para adaptar a interface da mutation do React Query
  const saveReceipt = useCallback(
    async (
      receipt: Receipt,
      forceReplace?: boolean
    ): Promise<SaveReceiptResponse> => {
      const result = await saveReceiptMutation.mutateAsync({
        receipt,
        sessionUserId,
        forceReplace,
      });

      if ("duplicate" in result && result.duplicate) {
        return {
          duplicate: true,
          existingReceipt: result.existingReceipt,
          contentMatchLevel: result.contentMatchLevel,
        };
      }
      if ("success" in result && result.success) {
        return { success: true, receipt: result.receipt };
      }
      return { success: false, error: "Unknown error" };
    },
    [saveReceiptMutation, sessionUserId]
  );

  const {
    currentReceipt,
    loading,
    scanning,
    error,
    duplicateReceipt,
    manualMode,
    manualData,
    manualItem,
    setManualItem,
    torch,
    torchSupported,
    nativeVideoRef,
    isNativeSupported,
    startCamera,
    stopCamera,
    applyTorch,
    handleScanSuccess,
    processRawText,
    saveCurrentReceipt,
    handleAddManualItem,
    handleRemoveManualItem,
    handleSaveManualReceipt,
    handleCancelManualReceipt,
    enterManualMode,
  } = useReceiptScanner({ saveReceipt, tab });

  const productSuggestions = useProductSuggestions(manualItem.name);

  // Estados derivados
  const isLoading = loading;
  const isScanning = scanning;

  // Handler de imagem para QR Code: decodifica o QR Code de uma foto ou imagem salva.
  const handleQrImageUpload = useCallback(
    async (event: React.ChangeEvent<HTMLInputElement>) => {
      const file = event.target.files?.[0];
      event.target.value = "";
      if (!file) return;

      const toastId = notify.loading('Lendo QR Code da imagem...');

      try {
        const decodedText = await decodeQRFromImage(file);
        notify.dismiss(toastId);

        if (!decodedText) {
          notify.error('Nenhum QR Code encontrado na imagem.');
          return;
        }

        await handleScanSuccess(decodedText);
      } catch (err) {
        notify.dismiss(toastId);
        const message = err instanceof Error ? err.message : 'Erro desconhecido';
        logger.error('ScannerTab', 'Erro ao ler QR Code da foto', err);
        notify.error(`Erro ao ler QR Code: ${message}`);
      }
    },
    [decodeQRFromImage, handleScanSuccess]
  );

  // Handler de imagem para IA: envia a imagem da nota para extração completa dos dados.
  const handleReceiptImageUpload = useCallback(
    async (event: React.ChangeEvent<HTMLInputElement>) => {
      const file = event.target.files?.[0];
      event.target.value = "";
      if (!file) return;

      const scannerStore = useScannerStore.getState();
      scannerStore.setPendingDictionaryEntries([]);
      scannerStore.setLoadingStep(null);
      scannerStore.setLoading(true);

      try {
        const { parseReceiptFromImage } = await import('../../services/imageReceiptParser');
        const result = await parseReceiptFromImage(file);

        // A IA terminou; agora a aplicação organiza os produtos reconhecidos.
        useScannerStore.getState().setLoadingStep("verifying_dict");

        // Passar os itens pela pipeline de normalização (consulta o dicionário e prepara novas entradas pendentes)
        const { processItemsPipeline } = await import('../../services/productService');

        const rawItemsForPipeline = result.receipt.items.map(item => ({
          name: item.name,
          qty: item.quantity.toString().replace('.', ','),
          unit: item.unit || 'UN',
          unitPrice: item.price.toString().replace('.', ','),
          total: (item.total ?? item.price * item.quantity).toString().replace('.', ','),
          // Repasse do desconto por item identificado pela IA (quando houver).
          ...(item.paid_price !== undefined && item.paid_price !== null
            ? { paidPrice: item.paid_price.toString().replace('.', ',') }
            : {}),
        }));

        const pipelineResult = await processItemsPipeline(rawItemsForPipeline);
        const processedItems = pipelineResult.items;
        useScannerStore.getState().setPendingDictionaryEntries(pipelineResult.dictionaryEntries);

        const processedReceipt = {
          ...result.receipt,
          items: processedItems,
        };

        // Atualiza o receipt processado no estado
        setCurrentReceipt(processedReceipt);

        // Confirma a leitura somente depois que a normalização também terminou.
        const confidenceMessages: Record<string, string> = {
          alta: 'Alta confiança na leitura.',
          media: 'Confiança média — revise os dados antes de salvar.',
          baixa: 'Confiança baixa — a imagem pode estar ilegível, revise cuidadosamente.',
        };
        const confMessage = confidenceMessages[result.confidence] || '';
        if (result.confidence === 'alta') {
          notify.success(`Nota identificada! ${confMessage}`);
        } else if (result.confidence === 'media') {
          notify.warning(`Nota identificada com ressalvas. ${confMessage}`);
        } else {
          notify.warning(`Leitura com baixa confiabilidade. ${confMessage}`);
        }
      } catch (err) {
        const message = err instanceof Error ? err.message : 'Erro desconhecido';
        logger.error('ScannerTab', 'Erro ao processar imagem com IA', err);
        notify.error(`Erro ao processar imagem: ${message}`);
      } finally {
        useScannerStore.getState().setLoading(false);
        useScannerStore.getState().setLoadingStep(null);
      }
    },
    [setCurrentReceipt]
  );

  const handleUrlSubmit = useCallback(
    async (url: string) => {
      await handleScanSuccess(url, { useExtension: false });
    },
    [handleScanSuccess]
  );

  const handleUrlSubmitExtension = useCallback(
    async (url: string) => {
      await handleScanSuccess(url);
    },
    [handleScanSuccess]
  );

  // Handler de reset (descartar)
  const handleReset = useCallback(() => {
    useScannerStore.getState().setPendingDictionaryEntries([]);
    setCurrentReceipt(null);
    stopCamera();
  }, [setCurrentReceipt, stopCamera]);

  // Handler de salvar nota (chamado pelo ResultScreen)
  const toastShownRef = useRef<string | null>(null);

  const persistPendingDictionaryEntries = useCallback(async (receipt: Receipt) => {
    const store = useScannerStore.getState();
    const pending = store.pendingDictionaryEntries;
    const receiptKeys = new Set(
      receipt.items
        .map((item) => item.normalized_key)
        .filter((key): key is string => Boolean(key)),
    );
    const entries = pending.filter((entry) => receiptKeys.has(entry.key));

    try {
      if (entries.length > 0) await updateDictionary(entries);
    } catch (err) {
      logger.error("ScannerTab", "Nota salva, mas não foi possível atualizar o dicionário de produtos", err);
      notify.warning("A nota foi salva, mas alguns produtos não foram adicionados ao dicionário.");
    } finally {
      store.setPendingDictionaryEntries([]);
    }
  }, []);

  const handleSaveCurrentReceipt = useCallback(async () => {
    if (!currentReceipt) return;

    useScannerStore.getState().setIsSaving(true);

    try {
      const result = await saveCurrentReceipt(currentReceipt);

      if ("success" in result && result.success) {
        await persistPendingDictionaryEntries(result.receipt);
        // Auto-inserir estabelecimento no dicionário se ainda não existir
        const key = normalizeKey(currentReceipt.establishment);
        if (!establishmentKeys.current.has(key) && toastShownRef.current !== currentReceipt.id) {
          toastShownRef.current = currentReceipt.id;
          void upsertEstablishment.mutateAsync({
            establishment: currentReceipt.establishment,
            nomeFantasia: currentReceipt.establishment,
          });
          notify.success(`Novo estabelecimento adicionado: ${currentReceipt.establishment}`);
        }

        // Sucesso: o currentReceipt já foi atualizado pelo saveCurrentReceipt
        // Vamos resetar após breve delay para mostrar o estado de sucesso
        setTimeout(() => {
          setCurrentReceipt(null);
          stopCamera();
        }, 1000);
      }
      // Se for duplicata, o DuplicateModal será exibido (lida no saveCurrentReceipt)
      // Se for erro, a notificação já foi mostrada
    } catch (err) {
      logger.error('ScannerTab', 'Erro ao salvar nota', err);
      notify.error('Erro ao salvar nota.');
    } finally {
      useScannerStore.getState().setIsSaving(false);
    }
  }, [currentReceipt, saveCurrentReceipt, setCurrentReceipt, stopCamera, upsertEstablishment, persistPendingDictionaryEntries]);

  // Handler de duplicata
  const handleSetDuplicateReceipt = useCallback(
    (receipt: typeof duplicateReceipt) => {
      setDuplicateReceipt(receipt);
    },
    [setDuplicateReceipt]
  );

  const handleForceSaveDuplicate = useCallback(async () => {
    if (!duplicateReceipt) return;

    // Re-salvar com forceReplace
    const result = await saveReceipt(duplicateReceipt, true);
    if ("success" in result && result.success) {
      await persistPendingDictionaryEntries(result.receipt);
      setCurrentReceipt(result.receipt);
      setDuplicateReceipt(null);
      setDuplicateExistingReceipt(null);
      notify.success('Nota atualizada com sucesso!');
      // Resetar após breve delay
      setTimeout(() => {
        setCurrentReceipt(null);
        stopCamera();
      }, 1000);
    }
  }, [duplicateReceipt, saveReceipt, setCurrentReceipt, setDuplicateReceipt, setDuplicateExistingReceipt, stopCamera, persistPendingDictionaryEntries]);

  // Calcular total do receipt
  const calculateTotal = useCallback(
    (items: ReceiptItem[]) => {
      return items.reduce((acc, item) => {
        // Se o item foi editado manualmente (preço pago diferente do preço original), calculamos dinamicamente
        const isEdited =
          item.paid_price !== undefined &&
          item.paid_price !== null &&
          item.price !== undefined &&
          item.price !== null &&
          item.paid_price !== item.price;
        if (isEdited) {
          return acc + (item.paid_price as number) * (item.quantity ?? 1);
        }
        if (item.total !== undefined && item.total !== null) {
          return acc + item.total;
        }
        if (item.paid_price !== undefined && item.paid_price !== null) {
          return acc + item.paid_price * (item.quantity ?? 1);
        }
        return acc + item.price * item.quantity;
      }, 0);
    },
    []
  );

  return (
    <>
      {/* Tela Manual */}
      {manualMode && (
        <ManualReceiptForm
          manualData={manualData}
          setManualData={(data) => useScannerStore.getState().setManualData(data)}
          manualItem={manualItem}
          setManualItem={setManualItem}
          onAddManualItem={handleAddManualItem}
          onRemoveManualItem={handleRemoveManualItem}
          onSaveManualReceipt={handleSaveManualReceipt}
          onCancel={handleCancelManualReceipt}
          calculateReceiptTotal={calculateTotal}
          establishmentOptions={establishmentOptions}
          productSuggestions={productSuggestions}
        />
      )}

      {/* Tela de Resultado (prioridade máxima) */}
      {!manualMode && currentReceipt && (
        <ResultScreen
          currentReceipt={currentReceipt}
          onReset={handleReset}
          onSave={handleSaveCurrentReceipt}
          isSaving={isSaving}
          calculateReceiptTotal={calculateTotal}
        />
      )}

      {/* Tela de Seleção de Método / Escaneamento */}
      {!manualMode && !currentReceipt && !isLoading && (
        <IdleScreen
          onStartCamera={() => startCamera('environment', handleScanSuccess)}
          onStopCamera={stopCamera}
          torch={torch}
          torchSupported={torchSupported}
          applyTorch={applyTorch}
          isNative={isNativeSupported}
          nativeVideoRef={nativeVideoRef}
          onQrPhoto={handleQrImageUpload}
          onQrGallery={handleQrImageUpload}
          onUrlSubmit={handleUrlSubmit}
          onUrlSubmitExtension={handleUrlSubmitExtension}
          onIaText={processRawText}
          onIaImage={handleReceiptImageUpload}
          onIaPhoto={handleReceiptImageUpload}
          onManualMode={enterManualMode}
          isLoading={isLoading}
          isScanning={isScanning}
          error={error}
        />
      )}

      {/* Tela de Loading */}
      {!manualMode && !currentReceipt && isLoading && (
        <LoadingScreen message="Analisando imagem com IA..." step={loadingStep} />
      )}

      {/* Modal de Duplicata */}
      {duplicateReceipt && (
        <DuplicateModal
          duplicateReceipt={duplicateReceipt}
          existingReceipt={duplicateExistingReceipt ?? duplicateReceipt}
          onCancel={() => {
            handleSetDuplicateReceipt(null);
            setDuplicateExistingReceipt(null);
          }}
          onForceSave={handleForceSaveDuplicate}
          matchLevel={duplicateMatchLevel ?? "exact"}
        />
      )}

      <div id="qr-image-reader" className="hidden" />
    </>
  );
}

export default ScannerTab;
