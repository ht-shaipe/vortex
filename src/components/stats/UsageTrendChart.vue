<template>
  <div class="trend flex flex-col gap-[var(--gap-md)]">
    <div class="trend-head flex items-center justify-between">
      <h2 class="sec-title m-0 text-13px font-semibold text-ink-2">调用趋势</h2>
      <div class="trend-legend flex items-center gap-12px text-11px text-ink-4">
        <span class="legend-item inline-flex items-center gap-4px">
          <span class="legend-dot rounded-full" :style="{ background: colors.accent }" />
          请求次数
        </span>
        <span class="legend-item inline-flex items-center gap-4px">
          <span class="legend-dot rounded-full" :style="{ background: colors.ok }" />
          Token 用量
        </span>
      </div>
    </div>
    <VChart class="trend-chart h-224px w-full" :option="option" autoresize />
  </div>
</template>

<script setup lang="ts">
/**
 * UsageTrendChart.vue — 用量趋势图
 * 职责：在同一张折线图中同时展示请求次数与 Token 用量趋势（双 Y 轴）。
 */
import { computed } from 'vue'
import VChart from 'vue-echarts'
import { use } from 'echarts/core'
import { LineChart } from 'echarts/charts'
import { GridComponent, TooltipComponent } from 'echarts/components'
import { CanvasRenderer } from 'echarts/renderers'
import { fmtCompact, fmtInt } from '@/lib/format'
import { useThemeColors } from '@/composables/useThemeColors'
import type { TrendPoint } from '@/lib/usageChart'

// 注册 ECharts 所需组件
use([LineChart, GridComponent, TooltipComponent, CanvasRenderer])

// Props 定义：data 为趋势数据点列表
const props = defineProps<{ data: TrendPoint[] }>()

const colors = useThemeColors() // 主题色（响应式）

/** 双序列同图：左轴=请求次数，右轴=Token 用量，共享 X 轴与 tooltip。 */
const option = computed(() => {
  const c = colors.value
  const points = props.data
  return {
    animationDuration: 240,
    grid: { left: 8, right: 8, top: 12, bottom: 4, containLabel: true },
    tooltip: {
      trigger: 'axis',
      backgroundColor: c.surface,
      borderColor: c.line,
      borderWidth: 1,
      textStyle: { color: c.ink, fontSize: 12 },
      axisPointer: {
        type: 'line',
        lineStyle: {
          color: c.accent,
          type: 'dashed',
          width: 1,
          opacity: 0.4,
        },
      },
      formatter: (params: unknown) => {
        const arr = params as { seriesName: string; value: number; color: string; dataIndex: number }[]
        if (!arr?.length) return ''
        const p = points[arr[0].dataIndex]
        const rows = arr
          .map(
            (it) =>
              `<div style="display:flex;align-items:center;gap:6px;">` +
              `<span style="display:inline-block;width:8px;height:8px;border-radius:999px;background:${it.color};"></span>` +
              `<span style="flex:1;color:${c.ink3};">${it.seriesName}</span>` +
              `<span style="font-weight:600;color:${c.ink};">${fmtInt(it.value)}</span>` +
              `</div>`,
          )
          .join('')
        return `<div style="font-weight:600;margin-bottom:4px;">${p?.date ?? ''}</div>${rows}`
      },
    },
    xAxis: {
      type: 'category',
      data: points.map((p) => p.label),
      boundaryGap: false,
      axisLine: { show: false },
      axisTick: { show: false },
      axisLabel: { color: c.ink4, fontSize: 11, hideOverlap: true },
    },
    yAxis: [
      {
        type: 'value',
        name: '次数',
        nameTextStyle: { color: c.ink4, fontSize: 10, padding: [0, 16, 0, 0] },
        axisLine: { show: false },
        axisTick: { show: false },
        axisLabel: { color: c.ink4, fontSize: 11, formatter: (v: number) => fmtCompact(v) },
        splitLine: { lineStyle: { color: c.line, type: 'dashed' } },
      },
      {
        type: 'value',
        name: 'Tokens',
        nameTextStyle: { color: c.ink4, fontSize: 10, padding: [0, 0, 0, 16] },
        axisLine: { show: false },
        axisTick: { show: false },
        axisLabel: { color: c.ink4, fontSize: 11, formatter: (v: number) => fmtCompact(v) },
        splitLine: { show: false },
      },
    ],
    series: [
      {
        name: '请求次数',
        type: 'line',
        yAxisIndex: 0,
        smooth: true,
        symbol: 'circle',
        showSymbol: false,
        symbolSize: 6,
        data: points.map((p) => p.requests),
        lineStyle: { width: 2, color: c.accent },
        itemStyle: { color: c.accent },
        emphasis: { disabled: true },
        areaStyle: {
          color: {
            type: 'linear',
            x: 0,
            y: 0,
            x2: 0,
            y2: 1,
            colorStops: [
              { offset: 0, color: c.accent },
              { offset: 1, color: 'transparent' },
            ],
          },
          opacity: 0.12,
        },
      },
      {
        name: 'Token 用量',
        type: 'line',
        yAxisIndex: 1,
        smooth: true,
        symbol: 'circle',
        showSymbol: false,
        symbolSize: 6,
        data: points.map((p) => p.tokens),
        lineStyle: { width: 2, color: c.ok },
        itemStyle: { color: c.ok },
        emphasis: { disabled: true },
        areaStyle: {
          color: {
            type: 'linear',
            x: 0,
            y: 0,
            x2: 0,
            y2: 1,
            colorStops: [
              { offset: 0, color: c.ok },
              { offset: 1, color: 'transparent' },
            ],
          },
          opacity: 0.1,
        },
      },
    ],
  }
})
</script>

<style scoped>
.legend-dot {
  width: 8px;
  height: 8px;
}
</style>
