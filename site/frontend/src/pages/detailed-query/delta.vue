<script setup lang="ts">
import {computed} from "vue";
import {DeltaData} from "./utils";

const props = defineProps<{
  delta: DeltaData | null;
}>();

const rendered = computed(() => {
  const delta = props.delta;
  if (delta === null) {
    return null;
  }

  const {from, percentage, isIntegral} = delta;
  const to = from + delta.delta;

  let classes: string;
  if (percentage > 1) {
    classes = "positive";
  } else if (percentage < -1) {
    classes = "negative";
  } else {
    classes = "neutral";
  }
  if (Math.abs(delta.delta) <= 0.05) {
    classes = "neutral";
  }
  let text: string;
  if (isIntegral) {
    text = delta.delta.toString();
  } else {
    text = delta.delta.toFixed(3);
  }
  if (percentage != Infinity && percentage != -Infinity) {
    text += `(${percentage.toFixed(1)}%)`.padStart(10, " ");
  } else {
    text += `-`.padStart(10, " ");
  }

  const title = `${from.toFixed(3)} to ${to.toFixed(3)} ≈ ${delta.delta.toFixed(
    3
  )}`;
  return {classes, text, title};
});
</script>

<template>
  <span v-if="rendered === null">-</span>
  <span v-else :class="rendered.classes" :title="rendered.title">{{
    rendered.text
  }}</span>
</template>

<style scoped lang="scss">
.positive,
.negative {
  font-weight: bold;
}

.neutral {
  color: var(--color-text-muted);
}
</style>
