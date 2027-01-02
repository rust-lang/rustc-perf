<script setup lang="ts">
import {
  createDelta,
  DeltaData,
  ExtendedProfileResponse,
  MonoItem,
} from "./utils";
import DeltaComponent from "./delta.vue";
import {computed, ComputedRef} from "vue";

const props = defineProps<{
  data: ExtendedProfileResponse;
}>();

const hasBaseline = computed(() => props.data.codegen_stats_baseline !== null);
const baselineItemMap: ComputedRef<Map<string, MonoItem>> = computed(
  () =>
    new Map(
      (props.data.codegen_stats_baseline?.items ?? []).map((i) => [i.name, i])
    )
);
const sortedMonoItems = computed(() => {
  const items = [...props.data.codegen_stats.items];
  items.sort((a, b) => a.name.localeCompare(b.name));
  return items;
});

// Compute the difference of a value between the baseline and the current
// version of the given mono item.
// Returns `null` if the item was not present in the baseline.
function computeDiff(
  item: MonoItem,
  extract: (item: MonoItem) => number
): DeltaData | null {
  const baseline = baselineItemMap.value.get(item.name);
  if (baseline === undefined) {
    return null;
  }
  const value = extract(item);
  const valueBaseline = extract(baseline);
  return createDelta(value, value - valueBaseline, true);
}
</script>

<template>
  <table v-if="data.codegen_stats !== null" class="data-table">
    <thead>
      <tr>
        <th>Mono item</th>
        <th>Size estimate</th>
        <th v-if="hasBaseline">diff.</th>
      </tr>
    </thead>
    <tbody>
      <tr v-for="item in sortedMonoItems" :key="item.name">
        <td>{{ item.name }}</td>
        <td>{{ item.size_estimate }}</td>
        <td v-if="hasBaseline">
          <DeltaComponent
            v-if="baselineItemMap.has(item.name)"
            :delta="computeDiff(item, (item) => item.size_estimate)"
          />
          <template v-else>not in parent</template>
        </td>
      </tr>
    </tbody>
  </table>
  <div v-else>Codegen stats are not available.</div>
</template>

<style scoped lang="scss">
@use "./table.scss";

table th:first-child {
  text-align: left;
}
</style>
