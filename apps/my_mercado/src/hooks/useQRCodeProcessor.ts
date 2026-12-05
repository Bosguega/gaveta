import { useCallback } from 'react';
import { notify } from '../utils/notifications';
import { errorMessages } from '../utils/errorMessages';
import { parseNFCeSP, parseRawTextReceipt } from '../services/receiptParser';
import { useScannerStore } from '../stores/useScannerStore';
import { useNfceExtension } from './useNfceExtension';
import { logger } from '../utils/logger';
import type { Receipt } from '../types/domain';
import type { LoadingStep } from '../types/scanner';

type SaveReceiptResponse =
  | { duplicate: true; existingReceipt: Receipt; contentMatchLevel?: "exact" | "probable" }
  | { success: true; receipt: Receipt }
  | { success: false; error: unknown };

type SaveReceiptFn = (receipt: Receipt, forceReplace?: boolean) => Promise<SaveReceiptResponse>;

function isDuplicateResult(
  result: SaveReceiptResponse,
): result is { duplicate: true; existingReceipt: Receipt; contentMatchLevel?: "exact" | "probable" } {
  return 'duplicate' in result && result.duplicate === true;
}

function isSuccessResult(
  result: SaveReceiptResponse,
): result is { success: true; receipt: Receipt } {
  return 'success' in result && result.success === true;
}

function setLoadingStep(step: LoadingStep | null) {
  useScannerStore.getState().setLoadingStep(step);
}

/**
 * Hook para processamento de QR Code e URL de NFC-e
 * Agora APENAS faz o parse e exibe no ResultScreen.
 * O salvamento é feito posteriormente pelo ScannerTab.
 */
const OFFLINE_MESSAGE =
  'Você está offline. O escaneamento de notas requer conexão com a internet. Tente novamente quando estiver online.';

export function useQRCodeProcessor(saveReceipt: SaveReceiptFn) {
  const { isAvailable, requestText } = useNfceExtension();
  const setLoading = useScannerStore((state) => state.setLoading);
  const setCurrentReceipt = useScannerStore((state) => state.setCurrentReceipt);
  const setPendingDictionaryEntries = useScannerStore((state) => state.setPendingDictionaryEntries);
  const setDuplicateReceipt = useScannerStore((state) => state.setDuplicateReceipt);
  const setDuplicateExistingReceipt = useScannerStore((state) => state.setDuplicateExistingReceipt);
  const setDuplicateMatchLevel = useScannerStore((state) => state.setDuplicateMatchLevel);
  const setError = useScannerStore((state) => state.setError);

  /**
   * Salva a nota atualmente exibida (chamado pelo ScannerTab)
   */
  const saveCurrentReceipt = useCallback(
    async (receipt: Receipt): Promise<SaveReceiptResponse> => {
      setLoadingStep('saving');
      try {
        const result = await saveReceipt(receipt);

        if (isDuplicateResult(result)) {
          logger.info('QRProcessor', 'Nota duplicada detectada');
          setDuplicateReceipt(receipt);
          setDuplicateExistingReceipt(result.existingReceipt);
          setDuplicateMatchLevel(result.contentMatchLevel ?? 'exact');
          notify.nfceDuplicate(result.existingReceipt.date.split(' ')[0]);
        } else if (isSuccessResult(result)) {
          logger.info('QRProcessor', 'Nota salva com sucesso!', result.receipt.id);
          setCurrentReceipt(result.receipt);
          notify.success('Nota fiscal processada com sucesso!');
        }

        return result;
      } catch (err: unknown) {
        logger.error('QRProcessor', 'Erro ao salvar nota', err);
        const errorMessage = err instanceof Error ? err.message : 'Erro desconhecido';
        notify.error(`Erro ao salvar: ${errorMessage}`);
        setError(errorMessage);
        return { success: false, error: err };
      } finally {
        setLoadingStep(null);
        // O loading é desligado externamente
      }
    },
    [saveReceipt, setCurrentReceipt, setDuplicateReceipt, setDuplicateExistingReceipt, setDuplicateMatchLevel, setError],
  );

  const processRawText = useCallback(
    async (text: string) => {
      logger.debug('QRProcessor', 'Processando texto manual');

      if (typeof navigator !== 'undefined' && !navigator.onLine) {
        logger.warn('QRProcessor', 'Offline: bloqueando processamento manual');
        notify.error(OFFLINE_MESSAGE, 10000);
        setError('Você está offline. Tente novamente quando estiver online.');
        return;
      }

      setLoading(true);
      setPendingDictionaryEntries([]);
      setLoadingStep('parsing');
      setError(null);

      try {
        const extractedData = await parseRawTextReceipt(text);

        if (!extractedData || !extractedData.items || extractedData.items.length === 0) {
          setError('Nenhum item encontrado no texto.');
          notify.error('Texto não contém itens válidos.');
          return;
        }

        logger.debug('QRProcessor', 'Processando produtos manuais na pipeline...');
        const { processItemsPipeline } = await import('../services/productService');
        
        const rawItemsForPipeline = extractedData.items.map(item => ({
          name: item.name,
          qty: item.quantity.toString().replace('.', ','),
          unit: item.unit || 'UN',
          unitPrice: item.price.toString().replace('.', ','),
          total: (item.total ?? item.price * item.quantity).toString().replace('.', ','),
          ...(item.paid_price !== undefined && item.paid_price !== null && item.paid_price < item.price
            ? { paidPrice: item.paid_price.toString().replace('.', ',') }
            : {}),
        }));

        const pipelineResult = await processItemsPipeline(rawItemsForPipeline, (step: LoadingStep) => {
          setLoadingStep(step);
        });
        const processedItems = pipelineResult.items;
        setPendingDictionaryEntries(pipelineResult.dictionaryEntries);

        const processedReceipt = {
          ...extractedData,
          items: processedItems
        };

        // Apenas exibe — NÃO salva ainda
        setCurrentReceipt(processedReceipt);
      } catch (err: unknown) {
        logger.error('QRProcessor', 'Erro ao processar texto', err);
        const errorMessage = err instanceof Error ? err.message : 'Erro desconhecido';
        notify.error(errorMessage);
        setError(errorMessage);
      } finally {
        setLoading(false);
        setLoadingStep(null);
      }
    },
    [setLoading, setCurrentReceipt, setError, setPendingDictionaryEntries]
  );

  const processQRCode = useCallback(
    async (decodedText: string, options?: { useExtension?: boolean }) => {
      logger.debug('QRProcessor', 'Processando QR Code', decodedText.substring(0, 100));

      if (typeof navigator !== 'undefined' && !navigator.onLine) {
        logger.warn('QRProcessor', 'Offline: bloqueando processamento de QR Code');
        notify.error(OFFLINE_MESSAGE, 10000);
        setError('Você está offline. Tente novamente quando estiver online.');
        return;
      }

      setLoading(true);
      setPendingDictionaryEntries([]);
      setLoadingStep('fetching');

      try {
        if (!decodedText || typeof decodedText !== 'string') {
          logger.error('QRProcessor', 'Texto inválido', decodedText);
          notify.qrCodeInvalid();
          throw new Error('Conteúdo do QR Code inválido.');
        }

        setError(null);

        // Verificar se é URL da NFC-e
        const isNfceUrl = decodedText.trim().includes('fazenda.sp.gov.br');

        logger.debug('QRProcessor', 'É URL NFC-e?', isNfceUrl);

        if (isNfceUrl && options?.useExtension !== false) {
          const available = await isAvailable();
          if (available) {
            notify.loading('Capturando nota fiscal via extensão...');
            try {
              const text = await requestText(decodedText.trim());
              await processRawText(text);
              return;
            } catch (err) {
              const errorMessage = err instanceof Error ? err.message : 'Erro desconhecido';
              notify.error(`Falha na captura da NFC-e: ${errorMessage}`);
              setError(errorMessage);
              setLoading(false);
              setLoadingStep(null);
              return;
            }
          }
          notify.error('Extensão NFC-e não encontrada. Use outro método de importação.');
          setError('Extensão NFC-e não encontrada.');
          setLoading(false);
          setLoadingStep(null);
          return;
        }

        if (isNfceUrl) {
          notify.loading('Buscando dados da NFC-e...');
        }

        logger.debug('QRProcessor', 'Chamando parseNFCeSP...');
        setLoadingStep('parsing');
        const extractedData = await parseNFCeSP(decodedText.trim());

        logger.debug('QRProcessor', 'Parse completado!', {
          itens: extractedData.items.length,
          estabelecimento: extractedData.establishment,
        });

        if (!extractedData || !extractedData.items || extractedData.items.length === 0) {
          logger.error('QRProcessor', 'Nenhum item extraído');
          const errorMsg = isNfceUrl
            ? errorMessages.NFC_E_NOT_FOUND
            : errorMessages.QR_CODE_INVALID;

          notify.error(errorMsg, 15000);
          setError('Falha ao extrair itens da nota.');
          return;
        }

        logger.debug('QRProcessor', 'Processando produtos na pipeline...');
        
        // Passar os itens crus para a pipeline
        const { processItemsPipeline } = await import('../services/productService');
        
        // Converter de ReceiptItem (que parseNFCeSP retornou de forma mascarada) para RawReceiptItem
        const rawItemsForPipeline = extractedData.items.map(item => ({
          name: item.name,
          qty: item.quantity.toString().replace('.', ','),
          unit: item.unit || 'UN',
          unitPrice: item.price.toString().replace('.', ','),
          total: (item.total ?? item.price * item.quantity).toString().replace('.', ',')
        }));

        const pipelineResult = await processItemsPipeline(rawItemsForPipeline, (step: LoadingStep) => {
          setLoadingStep(step);
        });
        const processedItems = pipelineResult.items;
        setPendingDictionaryEntries(pipelineResult.dictionaryEntries);

        // Atualizar receipt com itens processados
        const processedReceipt = {
          ...extractedData,
          items: processedItems
        };

        logger.debug('QRProcessor', 'Exibindo nota processada para revisão...');

        // Apenas exibe a nota no ResultScreen — NÃO salva ainda
        setCurrentReceipt(processedReceipt);
      } catch (err: unknown) {
        logger.error('QRProcessor', 'Erro ao processar QR Code', err);
        const errorMessage = err instanceof Error ? err.message : 'Erro desconhecido';
        if (errorMessage.includes('Falha ao obter HTML da NFC-e')) {
          notify.error(errorMessages.NFC_E_PROXY_ERROR, 15000);
        } else {
          notify.error(`Erro ao processar QR Code: ${errorMessage}`);
        }
        setError(errorMessage);
      } finally {
        setLoading(false);
        setLoadingStep(null);
      }
    },
    [setLoading, setCurrentReceipt, setError, setPendingDictionaryEntries, isAvailable, requestText, processRawText],
  );

  return {
    processQRCode,
    processRawText,
    saveCurrentReceipt,
  };
}
