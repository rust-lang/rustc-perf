<template>
  <div class="tooltip">
    ?
    <span class="tooltiptext">
      <slot></slot>
    </span>
  </div>
</template>

<style scoped lang="scss">
.tooltip {
  position: relative;
  border-radius: 50%;
  font-size: 12px;
  margin: 0 4px;
  border: 1px solid var(--color-border-tooltip-trigger);
  width: 16px;
  text-align: center;
  font-weight: bold;
  background: var(--color-surface-tooltip-trigger);
  cursor: pointer;
  display: inline-block;
}

.tooltip .tooltiptext {
  width: 180px;
  visibility: hidden;
  color: var(--color-text-inverse);
  background-color: var(--color-surface-tooltip);
  text-align: center;
  padding: 5px;
  border-radius: var(--radius-md);

  position: absolute;
  bottom: 125%;
  margin-left: -60px;

  opacity: 0;
  transition: opacity 0.3s, visibility 0.3s;
}

.tooltip:hover .tooltiptext {
  visibility: visible;
  opacity: 1;
}
</style>
