import { ChevronLeft, ChevronRight, Download, Maximize2, Minus, Plus, RotateCcw, X } from "lucide-react"
import { useRef, useState } from "react"
import { translate } from "./i18n"

export function ImagePreview({ src, label, openLabel = label, className, lazy = false, gallery, start = 0 }: {
  src: string; label: string; openLabel?: string; className?: string; lazy?: boolean;
  gallery?: readonly { src: string; label: string }[]; start?: number
}) {
  const dialog = useRef<HTMLDialogElement>(null)
  const opener = useRef<HTMLButtonElement>(null)
  const viewport = useRef<HTMLDivElement>(null)
  const drag = useRef<{ x: number; y: number; left: number; top: number } | null>(null)
  const [zoom, setZoom] = useState(1)
  const [open, setOpen] = useState(false)
  const [index, setIndex] = useState(start)
  const image = gallery?.[index] ?? { src, label }
  const canStep = (gallery?.length ?? 0) > 1
  function step(offset: number) {
    if (!gallery || !canStep) return
    setIndex((index + offset + gallery.length) % gallery.length)
    setZoom(1)
    viewport.current?.scrollTo(0, 0)
  }
  return <>
    <button ref={opener} type="button" className={`rw-image-opener ${className ?? ""}`} aria-label={openLabel} onClick={() => {
      setZoom(1)
      setIndex(start)
      setOpen(true)
      dialog.current?.showModal()
    }}>
      <img src={src} alt={label} loading={lazy ? "lazy" : undefined} />
      <Maximize2 size={14} aria-hidden="true" />
    </button>
    <dialog ref={dialog} className="rw-image-dialog" aria-label={image.label} onKeyDown={(event) => {
      if (!canStep || zoom !== 1 || (event.key !== "ArrowLeft" && event.key !== "ArrowRight")) return
      event.preventDefault()
      step(event.key === "ArrowLeft" ? -1 : 1)
    }} onClose={() => {
      setOpen(false)
      opener.current?.focus({ preventScroll: true })
    }}>
      {open && <>
        <div className="rw-image-toolbar">
          <span aria-live="polite">{image.label}</span>
          {canStep && <>
            <button type="button" aria-label={translate("chat.previousImage")} onClick={() => step(-1)}><ChevronLeft size={18} /></button>
            <button type="button" aria-label={translate("chat.nextImage")} onClick={() => step(1)}><ChevronRight size={18} /></button>
          </>}
          {gallery && <a href={image.src} download aria-label={translate("chat.downloadImage")}><Download size={17} /></a>}
          <button type="button" aria-label={translate("chat.mermaidZoomOut")} disabled={zoom === 1} onClick={() => setZoom(Math.max(1, zoom / 1.5))}><Minus size={18} /></button>
          <button type="button" aria-label={translate("chat.mermaidZoomIn")} disabled={zoom >= 6} onClick={() => setZoom(Math.min(6, zoom * 1.5))}><Plus size={18} /></button>
          <button type="button" aria-label={translate("chat.mermaidReset")} onClick={() => { setZoom(1); viewport.current?.scrollTo(0, 0) }}><RotateCcw size={17} /></button>
          <button type="button" aria-label={translate("chat.previewClose")} onClick={() => dialog.current?.close()} autoFocus><X size={18} /></button>
        </div>
        <div ref={viewport} className="rw-image-viewport" data-zoomed={zoom > 1 || undefined} tabIndex={0}
          onPointerDown={(event) => {
            if (zoom === 1 || event.pointerType === "touch" || event.button !== 0) return
            const element = event.currentTarget
            drag.current = { x: event.clientX, y: event.clientY, left: element.scrollLeft, top: element.scrollTop }
            element.setPointerCapture(event.pointerId)
          }}
          onPointerMove={(event) => {
            const start = drag.current
            if (start) event.currentTarget.scrollTo(start.left + start.x - event.clientX, start.top + start.y - event.clientY)
          }}
          onLostPointerCapture={() => { drag.current = null }}>
          <img src={image.src} alt={image.label} draggable={false} style={zoom === 1 ? undefined : { width: `${zoom * 100}%` }} />
        </div>
      </>}
    </dialog>
  </>
}
