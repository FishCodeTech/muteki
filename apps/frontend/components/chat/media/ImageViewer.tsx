"use client";

import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type KeyboardEvent as ReactKeyboardEvent,
  type PointerEvent as ReactPointerEvent,
  type ReactNode,
  type RefObject,
} from "react";
import { motion } from "motion/react";
import { cn } from "@/lib/cn";
import { Icon } from "@muteki/ui";
import {
  Button,
  IconButton,
  Menu,
  MenuItem,
  MenuSeparator,
  ModalOverlay,
  toast,
  EASE_OUT,
  useReducedMotion,
} from "@muteki/ui";

export interface ViewerImage {
  src: string;
  name: string;
  onDownload?: (() => void) | null;
}

const MIN_SCALE = 0.05;
const MAX_SCALE = 8;
const ZOOM_STEPS = [0.05, 0.1, 0.25, 0.33, 0.5, 0.67, 0.75, 1, 1.25, 1.5, 2, 3, 4, 6, 8];

type Size = { w: number; h: number };
type View = { fitted: boolean; scale: number; x: number; y: number; smooth: boolean };

const FITTED: View = { fitted: true, scale: 1, x: 0, y: 0, smooth: false };

function clampScale(value: number): number {
  return Math.min(MAX_SCALE, Math.max(MIN_SCALE, value));
}

function nextStep(current: number, direction: 1 | -1): number {
  if (direction > 0) return ZOOM_STEPS.find((step) => step > current + 0.001) ?? MAX_SCALE;
  return [...ZOOM_STEPS].reverse().find((step) => step < current - 0.001) ?? MIN_SCALE;
}

export function downloadImage(image: ViewerImage) {
  if (image.onDownload) {
    image.onDownload();
    return;
  }
  const anchor = document.createElement("a");
  anchor.href = image.src;
  anchor.download = image.name.split("/").pop() || "image";
  anchor.rel = "noopener";
  anchor.click();
}

async function copyImage(src: string): Promise<void> {
  const blob = await (await fetch(src)).blob();
  let png = blob;
  if (blob.type !== "image/png") {
    const bitmap = await createImageBitmap(blob);
    const canvas = document.createElement("canvas");
    canvas.width = bitmap.width;
    canvas.height = bitmap.height;
    const context = canvas.getContext("2d");
    if (!context) throw new Error("无法创建画布");
    context.drawImage(bitmap, 0, 0);
    png = await new Promise<Blob>((resolve, reject) => canvas.toBlob(
      (value) => (value ? resolve(value) : reject(new Error("图片编码失败"))),
      "image/png",
    ));
  }
  await navigator.clipboard.write([new ClipboardItem({ "image/png": png })]);
}

export function useImageStage(src: string, padding: number) {
  const stageRef = useRef<HTMLDivElement | null>(null);
  const [box, setBox] = useState<Size>({ w: 0, h: 0 });
  const [prevSrc, setPrevSrc] = useState(src);
  const [natural, setNatural] = useState<Size | null>(null);
  const [failed, setFailed] = useState(false);
  const [view, setView] = useState<View>(FITTED);
  const [dragging, setDragging] = useState(false);

  if (prevSrc !== src) {
    setPrevSrc(src);
    setNatural(null);
    setFailed(false);
    setView(FITTED);
    setDragging(false);
  }

  useLayoutEffect(() => {
    const stage = stageRef.current;
    if (!stage) return;
    const measure = () => setBox({ w: stage.clientWidth, h: stage.clientHeight });
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(stage);
    return () => observer.disconnect();
  }, []);

  const fitScale = natural && box.w > 0 && box.h > 0
    ? clampScale(Math.min(1, (box.w - padding * 2) / natural.w, (box.h - padding * 2) / natural.h))
    : 1;
  const scale = view.fitted ? fitScale : view.scale;

  const clampPan = useCallback((s: number, x: number, y: number) => {
    if (!natural) return { x: 0, y: 0 };
    const limitX = Math.max(0, (natural.w * s - box.w) / 2 + padding);
    const limitY = Math.max(0, (natural.h * s - box.h) / 2 + padding);
    return {
      x: Math.min(limitX, Math.max(-limitX, x)),
      y: Math.min(limitY, Math.max(-limitY, y)),
    };
  }, [natural, box.w, box.h, padding]);

  const pan = view.fitted ? { x: 0, y: 0 } : clampPan(scale, view.x, view.y);
  const overflows = Boolean(natural) && (natural!.w * scale > box.w + 0.5 || natural!.h * scale > box.h + 0.5);

  const live = useRef({ scale, pan, fitScale, overflows, clampPan });
  live.current = { scale, pan, fitScale, overflows, clampPan };

  const zoomTo = useCallback((target: number, anchor?: { x: number; y: number }, smooth = true) => {
    const { scale: current, pan: offset, clampPan: clamp } = live.current;
    const next = clampScale(target);
    const ax = anchor?.x ?? 0;
    const ay = anchor?.y ?? 0;
    const ratio = next / current;
    const moved = clamp(next, ax - (ax - offset.x) * ratio, ay - (ay - offset.y) * ratio);
    setView({ fitted: false, scale: next, x: moved.x, y: moved.y, smooth });
  }, []);

  const fit = useCallback(() => setView({ ...FITTED, smooth: true }), []);
  const zoomIn = useCallback(() => zoomTo(nextStep(live.current.scale, 1)), [zoomTo]);
  const zoomOut = useCallback(() => zoomTo(nextStep(live.current.scale, -1)), [zoomTo]);

  const anchorFor = (clientX: number, clientY: number) => {
    const rect = stageRef.current!.getBoundingClientRect();
    return { x: clientX - rect.left - rect.width / 2, y: clientY - rect.top - rect.height / 2 };
  };

  useEffect(() => {
    const stage = stageRef.current;
    if (!stage) return;
    const onWheel = (event: WheelEvent) => {
      const state = live.current;
      if (event.ctrlKey || event.metaKey) {
        event.preventDefault();
        const delta = Math.max(-60, Math.min(60, event.deltaY));
        const rect = stage.getBoundingClientRect();
        zoomTo(state.scale * Math.exp(-delta * 0.01), {
          x: event.clientX - rect.left - rect.width / 2,
          y: event.clientY - rect.top - rect.height / 2,
        }, false);
        return;
      }
      if (!state.overflows) return;
      event.preventDefault();
      const moved = state.clampPan(state.scale, state.pan.x - event.deltaX, state.pan.y - event.deltaY);
      setView({ fitted: false, scale: state.scale, x: moved.x, y: moved.y, smooth: false });
    };
    stage.addEventListener("wheel", onWheel, { passive: false });
    return () => stage.removeEventListener("wheel", onWheel);
  }, [zoomTo]);

  const drag = useRef<{ id: number; x: number; y: number; ox: number; oy: number; moved: boolean } | null>(null);
  const dragMoved = useRef(false);

  const stageHandlers = {
    onPointerDown: (event: ReactPointerEvent<HTMLDivElement>) => {
      dragMoved.current = false;
      if (event.button !== 0 || !live.current.overflows) return;
      drag.current = { id: event.pointerId, x: event.clientX, y: event.clientY, ox: live.current.pan.x, oy: live.current.pan.y, moved: false };
      event.currentTarget.setPointerCapture(event.pointerId);
    },
    onPointerMove: (event: ReactPointerEvent<HTMLDivElement>) => {
      const state = drag.current;
      if (!state || state.id !== event.pointerId) return;
      const dx = event.clientX - state.x;
      const dy = event.clientY - state.y;
      if (!state.moved && Math.hypot(dx, dy) < 3) return;
      state.moved = true;
      dragMoved.current = true;
      setDragging(true);
      const { scale: current, clampPan: clamp } = live.current;
      const moved = clamp(current, state.ox + dx, state.oy + dy);
      setView({ fitted: false, scale: current, x: moved.x, y: moved.y, smooth: false });
    },
    onPointerUp: (event: ReactPointerEvent<HTMLDivElement>) => {
      if (drag.current?.id !== event.pointerId) return;
      drag.current = null;
      setDragging(false);
    },
    onPointerCancel: () => {
      drag.current = null;
      setDragging(false);
    },
    onDoubleClick: (event: React.MouseEvent<HTMLDivElement>) => {
      if (!natural) return;
      if (view.fitted) {
        const { fitScale: base } = live.current;
        zoomTo(base < 1 ? 1 : Math.min(MAX_SCALE, base * 2), anchorFor(event.clientX, event.clientY));
      } else {
        fit();
      }
    },
  };

  const keyboard = (event: ReactKeyboardEvent | KeyboardEvent): boolean => {
    if (event.altKey) return false;
    const key = event.key;
    if (key === "+" || key === "=") { zoomIn(); return true; }
    if (key === "-" || key === "_") { zoomOut(); return true; }
    if (key === "0") { fit(); return true; }
    if (key === "1" && !event.metaKey && !event.ctrlKey) { zoomTo(1); return true; }
    return false;
  };

  const imageStyle: React.CSSProperties = natural ? {
    width: natural.w,
    height: natural.h,
    opacity: 1,
    transform: `translate(calc(-50% + ${pan.x}px), calc(-50% + ${pan.y}px)) scale(${scale})`,
    transformOrigin: "center center",
    transition: view.smooth && !dragging
      ? "transform 180ms var(--cx-ease-out), opacity 120ms var(--cx-ease-out)"
      : "opacity 120ms var(--cx-ease-out)",
  } : { transform: "translate(-50%, -50%)", opacity: 0 };

  return {
    stageRef,
    natural,
    failed,
    scale,
    fitted: view.fitted,
    overflows,
    dragging,
    dragMoved,
    imageStyle,
    stageHandlers,
    keyboard,
    zoomTo,
    zoomIn,
    zoomOut,
    fit,
    onImageLoad: (event: React.SyntheticEvent<HTMLImageElement>) => {
      const img = event.currentTarget;
      setNatural({ w: img.naturalWidth || 1, h: img.naturalHeight || 1 });
    },
    onImageError: () => setFailed(true),
  };
}

type ImageStage = ReturnType<typeof useImageStage>;

export function ZoomMenu({ stage, className }: { stage: ImageStage; className?: string }) {
  const percent = `${Math.round(stage.scale * 100)}%`;
  return (
    <Menu
      placement="bottom-end"
      ariaLabel="缩放"
      className="min-w-[180px]"
      trigger={(
        <Button size="sm" variant="ghost" iconRight="chevronDown" className={cn("cx-tabular min-w-[64px] justify-between", className)} aria-label={`缩放 ${percent}`} data-testid="image-zoom-menu">
          {percent}
        </Button>
      )}
    >
      <MenuItem icon="zoomIn" shortcut="+" keepOpen onSelect={stage.zoomIn}>放大</MenuItem>
      <MenuItem icon="zoomOut" shortcut="-" keepOpen onSelect={stage.zoomOut}>缩小</MenuItem>
      <MenuSeparator />
      <MenuItem checked={stage.fitted} shortcut="0" onSelect={stage.fit}>适应窗口</MenuItem>
      {[0.5, 1, 2].map((value) => (
        <MenuItem key={value} checked={!stage.fitted && Math.abs(stage.scale - value) < 0.001} shortcut={value === 1 ? "1" : undefined} onSelect={() => stage.zoomTo(value)}>
          {value * 100}%
        </MenuItem>
      ))}
    </Menu>
  );
}

export function ImageStageView({
  stage,
  src,
  name,
  className,
  imageClassName,
  onBackgroundClick,
  children,
}: {
  stage: ImageStage;
  src: string;
  name: string;
  className?: string;
  imageClassName?: string;
  onBackgroundClick?: () => void;
  children?: ReactNode;
}) {
  const imageRef = useRef<HTMLImageElement>(null);
  return (
    <div
      ref={stage.stageRef}
      {...stage.stageHandlers}
      onClick={(event) => {
        if (!onBackgroundClick || stage.dragMoved.current || event.target !== event.currentTarget) return;
        const image = stage.natural && imageRef.current?.getBoundingClientRect();
        if (image && event.clientX >= image.left && event.clientX <= image.right
          && event.clientY >= image.top && event.clientY <= image.bottom) return;
        onBackgroundClick();
      }}
      className={cn(
        "relative min-h-0 touch-none select-none overflow-hidden",
        stage.overflows ? (stage.dragging ? "cursor-grabbing" : "cursor-grab") : undefined,
        className,
      )}
      data-testid="image-stage"
      data-zoom={stage.scale.toFixed(3)}
      data-fitted={stage.fitted ? "true" : "false"}
    >
      {stage.failed ? (
        <div className="absolute inset-0 grid place-items-center text-center text-cx-sm text-cx-fg-3" role="alert">
          <span className="flex flex-col items-center gap-2">
            <Icon name="circleAlert" size={20} />
            图片无法显示：文件已损坏或格式不受支持
          </span>
        </div>
      ) : (
        <img
          key={src}
          ref={imageRef}
          src={src}
          alt={name}
          draggable={false}
          onLoad={stage.onImageLoad}
          onError={stage.onImageError}
          style={stage.imageStyle}
          className={cn("pointer-events-none absolute left-1/2 top-1/2 max-w-none", imageClassName)}
        />
      )}
      {!stage.natural && !stage.failed ? (
        <div className="pointer-events-none absolute inset-0 grid place-items-center text-cx-fg-4">
          <Icon name="loader" size={16} className="animate-spin" />
        </div>
      ) : null}
      {children}
    </div>
  );
}

export function ImageLightbox({
  images,
  index,
  open,
  onOpenChange,
  onIndexChange,
  solidBackground = false,
  returnFocusRef,
}: {
  images: ViewerImage[];
  index: number;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onIndexChange?: (index: number) => void;
  solidBackground?: boolean;
  returnFocusRef?: RefObject<HTMLElement | null>;
}) {
  const reduced = useReducedMotion();
  const [current, setCurrent] = useState(index);
  useEffect(() => { if (open) setCurrent(index); }, [open, index]);
  const safeIndex = Math.min(Math.max(current, 0), Math.max(images.length - 1, 0));
  const image = images[safeIndex];

  const go = (delta: number) => {
    if (images.length < 2) return;
    const next = (safeIndex + delta + images.length) % images.length;
    setCurrent(next);
    onIndexChange?.(next);
  };

  return (
    <ModalOverlay
      open={Boolean(open && image)}
      onOpenChange={onOpenChange}
      ariaLabel={image ? `查看图片 ${image.name}` : "查看图片"}
      testId="image-lightbox"
      returnFocusRef={returnFocusRef}
      className={solidBackground ? "bg-cx-sunken" : "bg-[color-mix(in_srgb,var(--cx-bg)_82%,transparent)] backdrop-blur-[8px]"}
    >
      {image ? (
        <>
          <LightboxBody
            image={image}
            position={images.length > 1 ? `${safeIndex + 1} / ${images.length}` : null}
            reduced={reduced}
            onClose={() => onOpenChange(false)}
            onPrev={images.length > 1 ? () => go(-1) : undefined}
            onNext={images.length > 1 ? () => go(1) : undefined}
          />
          {images.length > 1 ? (
            <div className="flex shrink-0 justify-center gap-2 overflow-x-auto px-6 pb-5" role="listbox" aria-label="图片列表">
              {images.map((item, itemIndex) => (
                <button
                  key={`${item.src}-${itemIndex}`}
                  type="button"
                  role="option"
                  aria-selected={itemIndex === safeIndex}
                  aria-label={item.name}
                  onClick={() => { setCurrent(itemIndex); onIndexChange?.(itemIndex); }}
                  className={cn(
                    "size-12 shrink-0 overflow-hidden rounded-lg bg-cx-sunken transition-[opacity,box-shadow]",
                    itemIndex === safeIndex
                      ? "opacity-100 shadow-[0_0_0_2px_var(--cx-accent)]"
                      : "opacity-60 shadow-[0_0_0_1px_var(--cx-border)] hover:opacity-100",
                  )}
                >
                  <img src={item.src} alt="" draggable={false} className="size-full object-cover" />
                </button>
              ))}
            </div>
          ) : null}
        </>
      ) : null}
    </ModalOverlay>
  );
}

function LightboxBody({
  image,
  position,
  reduced,
  onClose,
  onPrev,
  onNext,
}: {
  image: ViewerImage;
  position: string | null;
  reduced: boolean;
  onClose: () => void;
  onPrev?: () => void;
  onNext?: () => void;
}) {
  const stage = useImageStage(image.src, 24);
  const [copying, setCopying] = useState(false);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.isComposing) return;
      if ((event.target as HTMLElement | null)?.closest?.("[role='menu']")) return;
      if (event.key === "ArrowLeft" && onPrev) { event.preventDefault(); onPrev(); return; }
      if (event.key === "ArrowRight" && onNext) { event.preventDefault(); onNext(); return; }
      if ((event.metaKey || event.ctrlKey) && (event.key === "=" || event.key === "+" || event.key === "-" || event.key === "0")) {
        event.preventDefault();
        if (event.key === "0") stage.fit();
        else if (event.key === "-") stage.zoomOut();
        else stage.zoomIn();
        return;
      }
      if (!event.metaKey && !event.ctrlKey && stage.keyboard(event)) event.preventDefault();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });

  const copy = async () => {
    setCopying(true);
    try {
      await copyImage(image.src);
      toast({ title: "已复制图片" });
    } catch (error) {
      toast({ title: "复制图片失败", description: error instanceof Error ? error.message : String(error), tone: "danger" });
    } finally {
      setCopying(false);
    }
  };

  const dims = stage.natural ? `${stage.natural.w} × ${stage.natural.h}` : null;

  return (
    <>
      <header className="flex h-14 shrink-0 items-center gap-2 px-3 sm:gap-3 sm:px-4 [html:has(.desktop-titlebar)_&]:pl-[92px]" data-testid="image-lightbox-toolbar">
        <span className="flex min-w-0 flex-1 items-center gap-2 text-cx-sm">
          <Icon name="image" size={16} className="shrink-0 text-cx-fg-3" />
          <span className="truncate font-medium text-cx-fg" title={image.name}>{image.name}</span>
          {dims ? <span className="cx-tabular hidden shrink-0 text-cx-fg-4 sm:inline">{dims}</span> : null}
          {position ? <span className="cx-tabular shrink-0 text-cx-fg-4">· {position}</span> : null}
        </span>
        <span className="flex shrink-0 items-center gap-1 rounded-xl bg-cx-elevated/80 p-1 shadow-cx-sm ring-1 ring-cx-border-subtle">
          <IconButton size="sm" icon="zoomOut" label="缩小" shortcut="-" onClick={stage.zoomOut} />
          <ZoomMenu stage={stage} />
          <IconButton size="sm" icon="zoomIn" label="放大" shortcut="+" onClick={stage.zoomIn} />
        </span>
        <span className="flex shrink-0 items-center gap-1 rounded-xl bg-cx-elevated/80 p-1 shadow-cx-sm ring-1 ring-cx-border-subtle">
          <IconButton size="sm" icon={copying ? "loader" : "copy"} label="复制图片" disabled={copying} onClick={() => void copy()} />
          <IconButton size="sm" icon="download" label="下载" data-testid="image-lightbox-download" onClick={() => downloadImage(image)} />
          <IconButton size="sm" icon="x" label="关闭" shortcut="esc" data-testid="image-lightbox-close" onClick={onClose} />
        </span>
      </header>
      <motion.div
        className="relative flex min-h-0 flex-1"
        initial={reduced ? { opacity: 0 } : { opacity: 0, transform: "scale(0.97)" }}
        animate={reduced ? { opacity: 1, transition: { duration: 0.16, ease: EASE_OUT } } : { opacity: 1, transform: "scale(1)", transition: { duration: 0.2, ease: EASE_OUT } }}
      >
        <ImageStageView
          stage={stage}
          src={image.src}
          name={image.name}
          className="flex-1"
          imageClassName="rounded-lg shadow-cx-pop ring-1 ring-cx-border-subtle"
          onBackgroundClick={onClose}
        />
        {onPrev ? (
          <IconButton size="lg" icon="chevronLeft" label="上一张" shortcut="left" onClick={onPrev}
            className="absolute left-4 top-1/2 -translate-y-1/2 rounded-full bg-cx-elevated/90 shadow-cx-md ring-1 ring-cx-border-subtle" />
        ) : null}
        {onNext ? (
          <IconButton size="lg" icon="chevronRight" label="下一张" shortcut="right" onClick={onNext}
            className="absolute right-4 top-1/2 -translate-y-1/2 rounded-full bg-cx-elevated/90 shadow-cx-md ring-1 ring-cx-border-subtle" />
        ) : null}
      </motion.div>
    </>
  );
}

export function useImageLightbox(images: ViewerImage[]) {
  const [state, setState] = useState<{ open: boolean; index: number }>({ open: false, index: 0 });
  const openAt = useCallback((index = 0) => setState({ open: true, index }), []);
  const element = (
    <ImageLightbox
      images={images}
      index={state.index}
      open={state.open}
      onOpenChange={(open) => setState((prev) => ({ ...prev, open }))}
      onIndexChange={(index) => setState((prev) => ({ ...prev, index }))}
    />
  );
  return { openAt, element };
}

function parsePositiveDimension(value: number | string | undefined): number | null {
  if (typeof value === "number") return Number.isFinite(value) && value > 0 ? Math.round(value) : null;
  if (typeof value === "string" && /^\s*\d+(?:\.\d+)?\s*(?:px)?\s*$/i.test(value)) {
    const parsed = Number.parseFloat(value);
    return Number.isFinite(parsed) && parsed > 0 ? Math.round(parsed) : null;
  }
  return null;
}

function parseDataImageDimensions(src: string): { width: number; height: number } | null {
  const match = /^data:image\/(png|gif|webp|jpeg|jpg);base64,/i.exec(src);
  if (!match || typeof atob !== "function") return null;
  const kind = match[1].toLowerCase();
  const payload = src.slice(match[0].length);
  const maxChars = kind === "jpeg" || kind === "jpg" ? Math.min(payload.length, 87380) : Math.min(payload.length, 128);
  const aligned = maxChars - (maxChars % 4);
  if (aligned < 16) return null;
  let binary: string;
  try {
    binary = atob(payload.slice(0, aligned));
  } catch {
    return null;
  }
  const len = binary.length;
  const byteAt = (index: number) => binary.charCodeAt(index);
  const u16be = (index: number) => (byteAt(index) << 8) | byteAt(index + 1);
  const u16le = (index: number) => byteAt(index) | (byteAt(index + 1) << 8);
  const u32be = (index: number) => (((byteAt(index) << 24) | (byteAt(index + 1) << 16) | (byteAt(index + 2) << 8) | byteAt(index + 3)) >>> 0);
  const valid = (width: number, height: number) => (
    width > 0 && height > 0 && width <= 32768 && height <= 32768 ? { width, height } : null
  );
  if (kind === "png" && len >= 24 && byteAt(0) === 0x89 && byteAt(1) === 0x50 && byteAt(2) === 0x4e && byteAt(3) === 0x47) {
    return valid(u32be(16), u32be(20));
  }
  if (kind === "gif" && len >= 10 && binary.startsWith("GIF8")) {
    return valid(u16le(6), u16le(8));
  }
  if (kind === "webp" && len >= 30 && binary.startsWith("RIFF") && binary.slice(8, 12) === "WEBP") {
    const chunk = binary.slice(12, 16);
    if (chunk === "VP8 " && len >= 30) {
      return valid(u16le(26) & 0x3fff, u16le(28) & 0x3fff);
    }
    if (chunk === "VP8L" && len >= 25) {
      const bits = (byteAt(21) | (byteAt(22) << 8) | (byteAt(23) << 16) | (byteAt(24) << 24)) >>> 0;
      return valid((bits & 0x3fff) + 1, ((bits >>> 14) & 0x3fff) + 1);
    }
    if (chunk === "VP8X" && len >= 30) {
      const width = (byteAt(24) | (byteAt(25) << 8) | (byteAt(26) << 16)) + 1;
      const height = (byteAt(27) | (byteAt(28) << 8) | (byteAt(29) << 16)) + 1;
      return valid(width, height);
    }
  }
  if ((kind === "jpeg" || kind === "jpg") && len >= 4 && byteAt(0) === 0xff && byteAt(1) === 0xd8) {
    let offset = 2;
    while (offset + 9 < len) {
      while (offset < len && byteAt(offset) !== 0xff) offset += 1;
      while (offset < len && byteAt(offset) === 0xff) offset += 1;
      if (offset >= len) break;
      const marker = byteAt(offset);
      offset += 1;
      if (marker === 0xd9 || marker === 0xda) break;
      if ((marker >= 0xd0 && marker <= 0xd7) || marker === 0x01) continue;
      if (offset + 2 > len) break;
      const segLen = u16be(offset);
      if (segLen < 2 || offset + segLen > len) break;
      const isSof = (marker >= 0xc0 && marker <= 0xc3)
        || (marker >= 0xc5 && marker <= 0xc7)
        || (marker >= 0xc9 && marker <= 0xcb)
        || (marker >= 0xcd && marker <= 0xcf);
      if (isSof && segLen >= 7) {
        return valid(u16be(offset + 5), u16be(offset + 3));
      }
      offset += segLen;
    }
  }
  return null;
}

export function ExpandableImage({ src, alt, name, className, width, height, fixedFrame = false, onError, onDownload, onExpand }: {
  src: string;
  alt: string;
  name?: string;
  className?: string;
  width?: number | string;
  height?: number | string;
  fixedFrame?: boolean;
  onError?: () => void;
  onDownload?: (() => void) | null;
  onExpand?: (src: string, name: string, trigger: HTMLButtonElement) => void;
}) {
  const imageName = name || alt || "image";
  const lightbox = useImageLightbox([{ src, name: imageName, onDownload }]);
  const dims = useMemo(() => {
    const explicitW = parsePositiveDimension(width);
    const explicitH = parsePositiveDimension(height);
    if (explicitW && explicitH) return { width: explicitW, height: explicitH };
    return fixedFrame ? null : parseDataImageDimensions(src);
  }, [fixedFrame, height, src, width]);
  const buttonStyle = useMemo<CSSProperties | undefined>(() => {
    if (!dims) return undefined;
    const maxWidthAtHeightCap = (420 * dims.width) / dims.height;
    return {
      width: `min(100%, ${dims.width}px, ${maxWidthAtHeightCap.toFixed(2)}px)`,
      aspectRatio: `${dims.width} / ${dims.height}`,
    };
  }, [dims]);
  return (
    <>
      <button
        type="button"
        aria-label={`查看图片 ${name || alt || ""}`.trim()}
        onClick={(event) => onExpand ? onExpand(src, imageName, event.currentTarget) : lightbox.openAt(0)}
        className={dims ? "cx-md-img-button cx-md-img-button-sized" : "cx-md-img-button cx-md-img-frame"}
        style={buttonStyle}
      >
        <img
          src={src}
          alt={alt}
          width={dims?.width}
          height={dims?.height}
          loading="lazy"
          decoding="async"
          draggable={false}
          className={cn(className, dims ? "cx-md-img-sized" : "cx-md-img-contained")}
          onError={onError}
        />
      </button>
      {!onExpand && lightbox.element}
    </>
  );
}
