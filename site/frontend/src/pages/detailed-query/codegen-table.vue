<script setup lang="tsx">
import {ExtendedProfileResponse} from "./utils";

const props = defineProps<{
  data: ExtendedProfileResponse;
}>();
</script>

<template>
  <table v-if="data.codegen_stats !== null" class="data-table">
    <thead>
      <tr>
        <th>Mono item</th>
        <th>Size estimate</th>
      </tr>
    </thead>
    <tbody>
      <tr v-for="item in data.codegen_stats.items" :key="item.name">
        <td>{{ item.name }}</td>
        <td>{{ item.size_estimate }}</td>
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
