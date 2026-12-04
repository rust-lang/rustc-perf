<script setup lang="tsx">
import {h, ref, Ref} from "vue";
import {
  parseISO,
  differenceInHours,
  differenceInSeconds,
  format,
} from "date-fns";
import {
  formatISODate,
  formatSecondsAsDuration,
  parseDateIsoStringOrNull,
} from "../../utils/formatting";
import {
  CollectorConfig,
  BenchmarkJobStatus,
  isJobComplete,
  BenchmarkJob,
  BenchmarkJobKind,
} from "./data";
import CommitSha from "./commit-sha.vue";

const props = defineProps<{
  collector: CollectorConfig;
}>();

const FILTERS: BenchmarkJobStatus[] = [
  "InProgress",
  "Queued",
  "Success",
  "Failed",
];
const ACTIVE_FILTERS: Ref<Record<BenchmarkJobStatus, boolean>> = ref({
  InProgress: true,
  Queued: true,
  Success: false,
  Failed: true,
});

const showJobs: Ref<boolean> = ref(true);

function filterJobByStatus(status: string) {
  ACTIVE_FILTERS.value[status] = !ACTIVE_FILTERS.value[status];
}

function formatJobStatus(status: BenchmarkJobStatus): string {
  switch (status) {
    case "InProgress":
      return "In progress";
    case "Success":
    case "Failed":
    case "Queued":
      return status;
    default:
      return "Unknown";
  }
}
function formatJobKind(kind: BenchmarkJobKind): string {
  if (kind === "compiletime") {
    return "compile";
  }
  return kind;
}

function ActiveStatus({collector}: {collector: CollectorConfig}) {
  const now = new Date();
  const maxInactivityHours = 1;
  const lastHeartBeatAt = parseISO(collector.lastHeartbeatAt);
  const hourDiff = differenceInHours(now, lastHeartBeatAt);
  let statusText = "Waiting";
  let statusClass = "waiting";

  switch (collector.isActive) {
    case false:
      statusText = "Inactive";
      statusClass = "inactive";
      break;
    case true:
      if (hourDiff >= maxInactivityHours) {
        statusText = "Offline";
        statusClass = "offline";
      } else {
        const allJobsComplete = collector.jobs.every(isJobComplete);
        if (allJobsComplete) {
          statusText = "Waiting";
          statusClass = "waiting";
        } else {
          statusText = "Benchmarking";
          statusClass = "benchmarking";
        }
      }
      break;
  }

  return (
    <span class={`collector-sm-padding-left-right status ${statusClass}`}>
      {statusText}
    </span>
  );
}

function toggleShowJobs() {
  showJobs.value = !showJobs.value;
}

function formatBackend(job: BenchmarkJob): string {
  if (job.kind === "compiletime") {
    return job.backend;
  } else {
    return "";
  }
}
function formatProfile(job: BenchmarkJob): string {
  if (job.kind === "compiletime") {
    return job.profile;
  } else {
    return "";
  }
}
function timeSince(timestamp: string): string {
  const date = parseDateIsoStringOrNull(timestamp);
  if (date === null) {
    return "";
  }
  const now = new Date();
  const diffSeconds = differenceInSeconds(now, date);
  return formatSecondsAsDuration(diffSeconds);
}

// Takes a date like `2025-09-10T08:22:47.161348Z` and shows just the time
// portion (`08:22:47`).
function formatTime(dateString: string | null): string {
  const date = parseDateIsoStringOrNull(dateString);
  if (date === null) {
    return "";
  }
  return format(date, "HH:mm:ss");
}

function jobDuration(job: BenchmarkJob): string {
  if (!isJobComplete(job)) {
    return "";
  }
  const start = parseDateIsoStringOrNull(job.startedAt);
  const end = parseDateIsoStringOrNull(job.completedAt);
  const diff = differenceInSeconds(end, start);
  return `Job took ${formatSecondsAsDuration(diff)}`;
}

function averageCollectorDuration(collector: CollectorConfig): string {
  if (collector.averageDurationS) {
    return formatSecondsAsDuration(collector.averageDurationS);
  } else {
    return "Unknown";
  }
}
</script>

<template>
  <div class="collector-card">
    <div class="header">
      <div class="collector-name">
        <span>
          <strong class="collector-sm-padding-right">{{
            props.collector.name
          }}</strong>
          <span
            class="collector-sm-padding-left-right collector-left-divider"
            >{{ collector.target }}</span
          >
          <ActiveStatus :collector="collector" />
        </span>
      </div>
    </div>

    <div class="meta">
      <div class="collector-meta">
        <span class="collector-meta-name">
          <strong>Benchmark Set:</strong>
        </span>
        <span> #{{ collector.benchmarkSet }}</span>
      </div>

      <div class="collector-meta">
        <span class="collector-meta-name">
          <strong>Last Heartbeat:</strong>
        </span>
        <span>{{ formatISODate(collector.lastHeartbeatAt) }}</span>
      </div>

      <div
        class="collector-meta"
        title="The rustc-perf commit that the collector is currently built from."
      >
        <span class="collector-meta-name">
          <strong>Commit SHA:</strong>
        </span>
        <span
          ><a
            :href="`https://github.com/rust-lang/rustc-perf/commit/${collector.commitSha}`"
            >{{ collector.commitSha }}</a
          ></span
        >
      </div>
      <div
        class="collector-meta"
        title="Average duration to compute all jobs for the past few benchmark requests."
      >
        <span class="collector-meta-name">
          <strong>Average duration:</strong>
        </span>
        <span>{{ averageCollectorDuration(collector) }}</span>
      </div>
      <button @click="toggleShowJobs" class="show-jobs">
        <template v-if="showJobs">Hide jobs</template>
        <template v-else>Show jobs</template>
      </button>
    </div>

    <div v-if="showJobs" class="table-collector-wrapper">
      <div class="table-collector-status-filter-wrapper">
        <div class="table-collector-status-filters">
          <strong>Filter by job status:</strong>
          <div class="table-collector-status-filter-btn-wrapper">
            <template v-for="filter in FILTERS">
              <button
                :class="{
                  active: ACTIVE_FILTERS[filter],
                }"
                @click="filterJobByStatus(filter)"
              >
                {{ formatJobStatus(filter) }}
              </button>
            </template>
          </div>
        </div>
      </div>
      <table class="table-collector" style="border-collapse: collapse">
        <thead>
          <tr class="table-header-row">
            <th>Tag</th>
            <th>Status</th>
            <th>Started at</th>
            <th>Completed at</th>
            <th>Kind</th>
            <th>Backend</th>
            <th>Profile</th>
            <th>Attempts</th>
          </tr>
        </thead>
        <tbody>
          <template v-for="job in collector.jobs">
            <tr v-if="ACTIVE_FILTERS[job.status]">
              <td>
                <CommitSha :tag="job.requestTag" :truncate="true"></CommitSha>
              </td>
              <td>
                {{ formatJobStatus(job.status) }}
              </td>
              <td :title="`Started ${timeSince(job.startedAt)} ago`">
                {{ formatTime(job.startedAt) }}
              </td>
              <td :title="jobDuration(job)">
                {{ formatTime(job.completedAt) }}
              </td>
              <td>{{ formatJobKind(job.kind) }}</td>
              <td>{{ formatBackend(job) }}</td>
              <td>
                {{ formatProfile(job) }}
              </td>
              <td>
                {{ job.dequeCounter }}
              </td>
            </tr>
          </template>
        </tbody>
      </table>
    </div>
  </div>
</template>

<style lang="scss" scoped>
$sm-padding: 8px;
$sm-radius: var(--radius-lg);

.collector-card {
  border-radius: $sm-radius;
  flex-direction: column;
  justify-content: space-between;
  padding: 16px;
  display: flex;
  box-shadow: var(--shadow-card);
  margin: 0 8px 8px 0;
}
.collector-name {
  font-size: 1.5em;
  padding: $sm-padding;
}

.meta {
  padding: $sm-padding;
}

.collector-meta {
  display: flex;
}

.collector-meta-name {
  display: block;
  min-width: 140px;
}

.collector-left-divider {
  border-left: 2px solid var(--color-border);
}

.collector-right-divider {
  border-right: 2px solid var(--color-border);
}

.collector-sm-padding-left-right {
  padding: 0 $sm-padding;
}
.collector-sm-padding-left {
  padding-left: $sm-padding;
}
.collector-sm-padding-right {
  padding-right: $sm-padding;
}

.table-collector-status-filter-wrapper {
  padding: $sm-padding 0;
}

.table-collector-status-filters {
  display: flex;
  flex-direction: column;

  button {
    border: 1px solid var(--color-border-filter);
    border-radius: $sm-radius;
    margin-right: $sm-padding;
    padding: 5px 10px;

    &.active {
      font-weight: bold;
      border-width: 2px;
      border-color: var(--color-border-active);
    }
    &:hover {
      box-shadow: inset 0 0 2px var(--color-border-active);
    }
  }
}

.table-collector-status-filter-btn-wrapper {
  padding-top: $sm-padding;
  display: flex;
  flex-direction: row;
}

.status.benchmarking {
  background: var(--color-status-benchmarking);
  color: var(--color-text-inverse);
  font-weight: bold;
}
.status.waiting {
  background: var(--color-status-waiting);
  color: var(--color-text-inverse);
  font-weight: bold;
}
.status.inactive {
  background: var(--color-status-inactive);
  color: var(--color-text-inverse);
  font-weight: bold;
}
.status.offline {
  background: var(--color-status-offline);
  color: var(--color-text-inverse);
  font-weight: bold;
}

.table-collector-wrapper {
  padding: $sm-padding;
  margin: $sm-padding 0;
  background-color: var(--color-surface-muted);
  border-radius: $sm-radius;

  table {
    font-size: 1em;
    border-collapse: collapse;
    width: 100%;
  }
}
.table-collector {
  caption {
    caption-side: top;
    text-align: left;
    font-variant: small-caps;
    font-weight: bold;
    font-size: 1.5em;
  }

  .table-header-row {
    border-bottom: 1px solid var(--color-border);
  }

  th {
    padding: $sm-padding $sm-padding 0 $sm-padding;
    text-align: center;
  }

  td {
    padding: 5px 1px;
    text-align: center;
  }
}

.show-jobs {
  margin-top: 10px;
}
</style>
