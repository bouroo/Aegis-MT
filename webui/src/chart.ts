import { AreaSeries, createChart, type IChartApi, type ISeriesApi, type UTCTimestamp } from "lightweight-charts";

export interface ChartPoint {
  ts: number;
  price: number;
}

/** Deduplicates same-second ticks and sorts strictly ascending for lightweight-charts. */
function normalizeSeries(points: ChartPoint[]): { time: UTCTimestamp; value: number }[] {
  const bySecond = new Map<number, number>();
  for (const point of points) {
    if (!Number.isFinite(point.ts) || !Number.isFinite(point.price)) continue;
    bySecond.set(Math.floor(point.ts / 1000), point.price);
  }
  return Array.from(bySecond.entries())
    .sort((a, b) => a[0] - b[0])
    .map(([sec, value]) => ({
      time: sec as UTCTimestamp,
      value,
    }));
}

/** A standalone dark-themed area chart fed from recorded or streamed ticks. */
export class TickChart {
  private chart: IChartApi;
  private series: ISeriesApi<"Area">;
  private readonly container: HTMLElement;
  private lastTime: number | null = null;

  constructor(container: HTMLElement) {
    this.container = container;
    this.chart = createChart(container, {
      autoSize: true,
      layout: {
        background: { color: "#121821" },
        textColor: "#8b949e",
        fontFamily: 'system-ui, -apple-system, "Segoe UI", Roboto, sans-serif',
        fontSize: 12,
      },
      grid: {
        vertLines: { color: "rgba(38, 48, 65, 0.65)" },
        horzLines: { color: "rgba(38, 48, 65, 0.65)" },
      },
      rightPriceScale: {
        borderColor: "#263041",
        scaleMargins: { top: 0.12, bottom: 0.12 },
      },
      timeScale: {
        borderColor: "#263041",
        timeVisible: true,
        secondsVisible: true,
        fixLeftEdge: true,
        rightOffset: 2,
      },
      crosshair: {
        mode: 1,
        vertLine: { color: "rgba(59, 130, 246, 0.45)", labelBackgroundColor: "#1f6feb" },
        horzLine: { color: "rgba(59, 130, 246, 0.45)", labelBackgroundColor: "#1f6feb" },
      },
    });
    this.series = this.chart.addSeries(AreaSeries, {
      lineColor: "#3b82f6",
      topColor: "rgba(59, 130, 246, 0.28)",
      bottomColor: "rgba(59, 130, 246, 0.01)",
      lineWidth: 2,
      priceFormat: { type: "price", precision: 5, minMove: 0.00001 },
      crosshairMarkerRadius: 4,
      crosshairMarkerBackgroundColor: "#60a5fa",
      crosshairMarkerBorderColor: "#0b0f14",
    });
  }

  setData(points: ChartPoint[]): void {
    const normalized = normalizeSeries(points);
    this.series.setData(normalized);
    this.lastTime = normalized.length > 0 ? normalized[normalized.length - 1].time : null;
    if (normalized.length > 0) {
      this.chart.timeScale().fitContent();
    }
  }

  append(ts: number, price: number): void {
    if (!Number.isFinite(ts) || !Number.isFinite(price)) return;
    const sec = Math.floor(ts / 1000) as UTCTimestamp;
    if (this.lastTime !== null && sec < this.lastTime) return;
    this.series.update({ time: sec, value: price });
    this.lastTime = sec;
  }

  resize(): void {
    this.chart.applyOptions({ width: this.container.clientWidth, height: this.container.clientHeight });
  }

  destroy(): void {
    this.chart.remove();
  }
}
