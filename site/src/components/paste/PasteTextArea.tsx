import React, {
  forwardRef,
  useCallback,
  useEffect,
  useImperativeHandle,
  useMemo,
  useRef,
  useState,
} from "react";
import EditorModule from "react-simple-code-editor";
import { getPrismLanguage } from "@/utils/language-utils";
import { highlightWithPrism } from "@/utils/prism-utils";
import { usePrismTheme } from "@/utils/prism-theme-utils";
import { Loader2, Upload } from "lucide-react";
import { MAX_PASTE_BYTES } from "@/lib/limits";
import { escapeHtml } from "@/lib/prism-grammar";

// The package is CommonJS with an `exports.default`. Vite resolves its default
// import to the whole `module.exports`, while Vitest unwraps it.
const Editor =
  (EditorModule as unknown as { default?: typeof EditorModule }).default ??
  EditorModule;

/** Documents up to this size are re-highlighted on every edit. */
const SYNC_HIGHLIGHT_CHARS = 20_000;
/** Larger documents are highlighted after this long without edits. */
const HIGHLIGHT_IDLE_MS = 400;
/**
 * Editable documents beyond this size stay plain text: their highlighted
 * markup is megabytes of spans and costs seconds of DOM work per pass.
 * Read-only views are still highlighted (once, on load).
 */
const MAX_EDITABLE_HIGHLIGHT_CHARS = 100_000;

export interface PasteTextAreaHandle {
  getTextarea: () => HTMLTextAreaElement | null;
}

export type ByteStats = {
  lines: number;
  bytes: number;
  encryptedBytes: number;
  remaining: number;
};

type PasteTextAreaProps = {
  text: string;
  setText: (text: string) => void;
  language: string;
  readOnly?: boolean;
  isLoading?: boolean;
  showLineNumbers?: boolean;
  autoFocus?: boolean;
  maxCharacters?: number;
  onLimitExceeded?: (isExceeded: boolean) => void;
  onByteStatsChange?: (stats: ByteStats) => void;
  placeholder?: string;
  onFileDrop?: (files: File[]) => void;
  dropDisabled?: boolean;
  dropOverlayText?: string;
};

/**
 * Calculates the byte length of a string in UTF-8 encoding
 * This exactly matches Rust's String.as_bytes().len() behavior
 */
function getUtf8ByteLength(str: string): number {
  // The TextEncoder uses UTF-8 by default
  const encoder = new TextEncoder();
  const bytes = encoder.encode(str);
  return bytes.length;
}

/**
 * Estimate encrypted size after AES encryption and base64 encoding
 * The actual size may vary slightly but this gives a close approximation
 */
function getEstimatedEncryptedSize(byteLength: number): number {
  // AES-GCM adds 16 bytes for the auth tag + 12 bytes for IV
  const encryptedSize = byteLength + 28;
  // Base64 encoding increases size by approximately 4/3
  return Math.ceil(encryptedSize * 1.34);
}

const PasteTextArea = forwardRef<PasteTextAreaHandle, PasteTextAreaProps>(
  (
    {
      text,
      setText,
      language,
      readOnly = false,
      isLoading = false,
      showLineNumbers = true,
      autoFocus = true,
      maxCharacters = MAX_PASTE_BYTES,
      onLimitExceeded,
      onByteStatsChange,
      placeholder = "Paste away! Your pastes are securely encrypted by your browser before they're saved to our server.",
      onFileDrop,
      dropDisabled = false,
      dropOverlayText = "Drop file here",
    },
    ref,
  ) => {
    const { background, textColor } = usePrismTheme();
    const editorRef = useRef<HTMLDivElement>(null);
    const [isDragOver, setIsDragOver] = useState(false);
    const dragCounterRef = useRef(0);

    const dropEnabled = !!onFileDrop && !dropDisabled;

    const handleDragEnter = useCallback(
      (e: React.DragEvent) => {
        e.preventDefault();
        if (!dropEnabled) return;
        dragCounterRef.current++;
        setIsDragOver(true);
      },
      [dropEnabled],
    );

    const handleDragOver = useCallback((e: React.DragEvent) => {
      e.preventDefault();
    }, []);

    const handleDragLeave = useCallback(
      (e: React.DragEvent) => {
        e.preventDefault();
        if (!dropEnabled) return;
        dragCounterRef.current--;
        if (dragCounterRef.current <= 0) {
          dragCounterRef.current = 0;
          setIsDragOver(false);
        }
      },
      [dropEnabled],
    );

    const handleDrop = useCallback(
      (e: React.DragEvent) => {
        e.preventDefault();
        dragCounterRef.current = 0;
        setIsDragOver(false);
        if (!dropEnabled || !onFileDrop) return;
        const files = Array.from(e.dataTransfer.files);
        if (files.length > 0) onFileDrop(files);
      },
      [dropEnabled, onFileDrop],
    );

    useImperativeHandle(ref, () => ({
      getTextarea: () => editorRef.current?.querySelector("textarea") ?? null,
    }));
    // Highlighted HTML for the last (code, language) pair. The editor calls
    // `highlight` on every render, and most renders (stats, drag state,
    // parent updates) don't change the text.
    const highlightCacheRef = useRef<{
      code: string;
      language: string;
      html: string;
      highlighted: boolean;
    } | null>(null);

    // Large documents are only highlighted once typing pauses, and large
    // editable ones not at all (see MAX_EDITABLE_HIGHLIGHT_CHARS).
    const highlightLimit = readOnly ? Infinity : MAX_EDITABLE_HIGHLIGHT_CHARS;
    const [settledText, setSettledText] = useState(text);
    useEffect(() => {
      if (text.length <= SYNC_HIGHLIGHT_CHARS || text.length > highlightLimit) return;
      const timer = setTimeout(() => setSettledText(text), HIGHLIGHT_IDLE_MS);
      return () => clearTimeout(timer);
    }, [text, highlightLimit]);

    const lineCount = useMemo(() => {
      let count = 1;
      for (let i = text.indexOf("\n"); i !== -1; i = text.indexOf("\n", i + 1)) {
        count++;
      }
      return count;
    }, [text]);

    // Calculate if theme is light based on background luminance
    const isLightTheme = (() => {
      // Parse hex color to RGB
      const hex = background.replace("#", "");
      if (hex.length !== 6) return false;

      const r = parseInt(hex.substring(0, 2), 16);
      const g = parseInt(hex.substring(2, 4), 16);
      const b = parseInt(hex.substring(4, 6), 16);

      // Calculate relative luminance (sRGB)
      const luminance = (0.299 * r + 0.587 * g + 0.114 * b) / 255;
      return luminance > 0.5;
    })();

    // Auto-focus the editor when the component mounts
    useEffect(() => {
      if (autoFocus && editorRef.current && !readOnly && !isLoading) {
        const textarea = editorRef.current.querySelector("textarea");
        if (textarea) {
          setTimeout(() => {
            textarea.focus();
          }, 0);
        }
      }
    }, [autoFocus, readOnly, isLoading]);

    // Ensure styles are applied properly when theme changes
    useEffect(() => {
      if (editorRef.current) {
        // Apply styles directly to ensure they're respected
        const elements = editorRef.current.querySelectorAll(
          "pre, code, textarea",
        );
        elements.forEach((el) => {
          const elem = el as HTMLElement;
          elem.style.backgroundColor = background;
          elem.style.color = textColor;
        });
      }
    }, [background, textColor]);

    // Report size stats whenever text changes
    useEffect(() => {
      const bytes = text ? getUtf8ByteLength(text) : 0;
      const encryptedBytes = text ? getEstimatedEncryptedSize(bytes) : 0;
      const stats = {
        lines: text ? lineCount : 0,
        bytes,
        encryptedBytes,
        remaining: maxCharacters - encryptedBytes,
      };

      onByteStatsChange?.(stats);
      onLimitExceeded?.(stats.remaining < 0);
    }, [text, lineCount, maxCharacters, onLimitExceeded, onByteStatsChange]);

    const prismLanguage = getPrismLanguage(language);

    const highlightCode = useCallback(
      (code: string) => {
        if (!code) return "";

        // While a large document is being edited, show plain text so each
        // keystroke doesn't re-tokenize the whole document.
        const highlight =
          code.length <= SYNC_HIGHLIGHT_CHARS ||
          (code.length <= highlightLimit && code === settledText);

        const cached = highlightCacheRef.current;
        if (
          cached &&
          cached.code === code &&
          cached.language === prismLanguage &&
          cached.highlighted === highlight
        ) {
          return cached.html;
        }

        const html = highlight
          ? highlightWithPrism(code, prismLanguage)
          : escapeHtml(code);
        highlightCacheRef.current = { code, language: prismLanguage, html, highlighted: highlight };
        return html;
      },
      [prismLanguage, settledText, highlightLimit],
    );

    // Line numbers only re-render when the number of lines changes
    const lineNumbers = useMemo(() => {
      if (!showLineNumbers) return null;

      // Calculate appropriate colors for line numbers
      const lineNumberColor = isLightTheme
        ? `rgba(0, 0, 0, 0.1)` // Dark color with opacity for light themes
        : `rgba(255, 255, 255, 0.4)`; // Light color with opacity for dark themes

      const lineNumberBgColor = isLightTheme
        ? `rgba(0, 0, 0, 0.05)` // Dark bg with opacity for light themes
        : `rgba(255, 255, 255, 0.02)`; // Light bg with opacity for dark themes

      return (
        <div
          data-testid="line-numbers"
          className="absolute left-0 top-0 w-12 min-h-full text-sm pt-3 select-none pointer-events-none z-[1]"
          style={{
            backgroundColor: lineNumberBgColor,
            color: lineNumberColor,
          }}
        >
          {Array.from({ length: lineCount }, (_, i) => (
            <div key={i} className="px-2 text-right h-[21px] leading-[21px]">
              {i + 1}
            </div>
          ))}
        </div>
      );
    }, [showLineNumbers, isLightTheme, lineCount]);

    return (
      <div
        className="flex-1 text-card-foreground flex flex-col relative w-full h-full min-h-0 min-w-0"
        onDragEnter={handleDragEnter}
        onDragOver={handleDragOver}
        onDragLeave={handleDragLeave}
        onDrop={handleDrop}
      >
        {isDragOver && dropEnabled && (
          <div className="absolute inset-0 z-20 flex flex-col items-center justify-center bg-primary/5 backdrop-blur-sm border-2 border-dashed border-primary rounded pointer-events-none">
            <Upload className="h-8 w-8 text-primary mb-2" />
            <span className="text-primary text-sm font-medium">
              {dropOverlayText}
            </span>
          </div>
        )}
        <div
          ref={editorRef}
          className="editor-scroll-container absolute inset-0 overflow-auto overscroll-contain font-mono flex flex-col"
          style={{ backgroundColor: background }}
        >
          {isLoading && (
            <div className="absolute inset-0 bg-background/80 flex items-center justify-center z-10">
              <div className="flex flex-col items-center gap-2">
                <Loader2 className="h-8 w-8 animate-spin text-primary" />
                <p className="text-sm text-muted-foreground">Processing...</p>
              </div>
            </div>
          )}
          {lineNumbers}
          <Editor
            value={text}
            onValueChange={readOnly || isLoading ? () => {} : setText}
            highlight={highlightCode}
            disabled={readOnly || isLoading}
            padding={12}
            className="editor-container min-h-full shrink-0"
            style={{
              background: `${background} !important`,
              color: `${textColor} !important`,
              transition:
                "background-color 0.2s ease-in-out, color 0.2s ease-in-out",
              fontFamily: "inherit",
              marginLeft: showLineNumbers ? "3.5rem" : "0",
              whiteSpace: "pre",
              minWidth: "fit-content",
            }}
            textareaClassName="outline-none relative z-[2] text-white/50"
            placeholder={placeholder}
          />
        </div>
      </div>
    );
  },
);

PasteTextArea.displayName = "PasteTextArea";

export default PasteTextArea;
