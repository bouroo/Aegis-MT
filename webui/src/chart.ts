import { createChart, LineSeries, type IChartApi, type ISeriesApi, type UTCTimestamp } from "lightweight-charts";

/** A standalone price chart fed from recorded or streamed ticks. */
export class TickChart {
  private chart: IChartApi;
  private series: ISeriesApi<"Line">;
  private readonly container: HTMLElement;

  constructor(container: HTMLElement) {
    this.container = container;
    this.chart = createChart(container, {
      autoSize: true,
      layout: { background: { color: "#ffffff" }, textColor: "#1c2330" },
      grid: { vertLines: { color: "#eef1f5" }, horzLines: { color: "#eef1f5" } },
      rightPriceScale: { borderColor: "#d9dde3" },
      timeScale: { borderColor: "#d9dde3", timeVisible: true },
      crosshair: { mode: 1 },
    });
    this.series = this.chart.addSeries(LineSeries, {
      color: "#1f6feb",
      lineWidth: 2,
      priceFormat: { type: "price", precision: 5, minMove: 0.00001 },
    });
  }

  setData(points: { ts: number; price: number }[]): void {
    this.series.setData(
      points.map((point) => ({
        time: Math.floor(point.ts / 1000) as UTCTimestamp,
        value: point.price,
      })),
    );
    this.chart.timeScale().fitContent();
  }

  append(ts: number, price: number): void {
    this.series.update({
      time: Math.floor(ts / 1000) as UTCTimestamp,
      value: price,
    });
  }

  resize(): void {
    this.chart.applyOptions({ width: this.container.clientWidth, height: this.container.clientHeight });
  }

  destroy(): void {
    this.chart.remove();
  }
}
