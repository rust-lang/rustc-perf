<script setup lang="ts">
import {ref, Ref, computed} from "vue";
import {getUrlParams} from "../../utils/navigation";
import {postMsgpack} from "../../utils/requests";
import {SELF_PROFILE_DATA_URL} from "../../urls";
import {openTraceInPerfetto} from "../../perfetto";
import {
  Selector,
  ExtendedProfileResponse,
  createTitleData,
  createDownloadLinksData,
  createArtifactData,
} from "./utils";
import {Profile} from "../compare/compile/common";
import TabComponent from "../../components/tab.vue";
import QueryTable from "./query-table.vue";
import CodegenTable from "./codegen-table.vue";

const loading = ref(true);
const data: Ref<ExtendedProfileResponse | null> = ref(null);
const selector: Ref<Selector | null> = ref(null);

// Computed properties for UI data
const titleData = computed(() => createTitleData(selector.value));
const downloadLinksData = computed(() =>
  createDownloadLinksData(selector.value)
);
const artifactData = computed(() => createArtifactData(data.value));

function handlePerfettoClick(link: string, title: string) {
  openTraceInPerfetto(link, title);
}

async function loadData() {
  const params = getUrlParams();
  const {
    commit,
    base_commit,
    benchmark,
    scenario,
    backend,
    target,
    frontend_threads,
  } = params;

  // To maintain backwards compatibility of URLs, parse the profile from the
  // benchmark URL parameter
  // We turn <benchmark>-<profile> into two separate parameters for the backend
  let parts: string[];
  if (benchmark.endsWith("-doc-json")) {
    parts = [benchmark.slice(0, -"-doc-json".length), "doc-json"];
  } else {
    parts = benchmark.split("-");
  }
  const profile = parts[parts.length - 1];
  const benchmarkSeparate = parts.slice(0, parts.length - 1).join("-");

  const currentSelector: Selector = {
    commit,
    base_commit: base_commit ?? null,
    benchmark: benchmarkSeparate,
    scenario,
    profile: profile as Profile,
    backend,
    target,
    frontend_threads,
  };
  selector.value = currentSelector;

  const response = await postMsgpack<ExtendedProfileResponse>(
    SELF_PROFILE_DATA_URL,
    currentSelector
  );
  data.value = response;
  loading.value = false;
}

enum Tab {
  Queries = "queries",
  CodegenUnits = "codegen-units",
}

const activeTab: Ref<Tab> = ref(Tab.Queries);

loadData();
</script>

<template>
  <div>
    <div v-if="loading">
      <p>Loading...</p>
    </div>
    <div v-else id="content">
      <h3 id="title">
        {{ titleData.text }}
        <template v-if="selector?.base_commit">
          <br />diff vs base {{ selector.base_commit.substring(0, 10) }},
          <a :href="titleData.baseHref">query info for just base commit</a>
          <br />
          <a :href="titleData.selfHref">query info for just this commit</a>
        </template>
      </h3>

      <div id="raw-urls">
        <template v-if="downloadLinksData.baseLinks">
          Download/view
          <a :href="downloadLinksData.baseLinks.raw">raw</a>,
          <a :href="downloadLinksData.baseLinks.flamegraph">flamegraph</a>,
          <a :href="downloadLinksData.baseLinks.crox">crox</a>,
          <a :href="downloadLinksData.baseLinks.codegen">codegen-schedule</a>
          (<a
            href="#"
            @click.prevent="
              handlePerfettoClick(
                downloadLinksData.baseLinks.perfetto.link,
                downloadLinksData.baseLinks.perfetto.traceTitle
              )
            "
            >Perfetto</a
          >,
          <a :href="downloadLinksData.baseLinks.firefox">Firefox profiler</a>)
          results for {{ selector?.base_commit?.substring(0, 10) }} (base
          commit)
          <br />
        </template>

        Download/view
        <a :href="downloadLinksData.newLinks.raw">raw</a>,
        <a :href="downloadLinksData.newLinks.flamegraph">flamegraph</a>,
        <a :href="downloadLinksData.newLinks.crox">crox</a>,
        <a :href="downloadLinksData.newLinks.codegen">codegen-schedule</a>
        (<a
          href="#"
          @click.prevent="
            handlePerfettoClick(
              downloadLinksData.newLinks.perfetto.link,
              downloadLinksData.newLinks.perfetto.traceTitle
            )
          "
          >Perfetto</a
        >, <a :href="downloadLinksData.newLinks.firefox">Firefox profiler</a>)
        results for {{ selector?.commit?.substring(0, 10) }} (new commit)

        <template v-if="downloadLinksData.diffLink">
          <br />
          Diff: <a :href="downloadLinksData.diffLink">codegen-schedule</a>
        </template>

        <template v-if="downloadLinksData.localCommands.base">
          <br />
          Local profile (base):
          <code>{{ downloadLinksData.localCommands.base }}</code>
        </template>

        <br />
        Local profile (new):
        <code>{{ downloadLinksData.localCommands.new }}</code>

        <template v-if="downloadLinksData.localCommands.diff">
          <br />
          Local profile (diff):
          <code>{{ downloadLinksData.localCommands.diff }}</code>
        </template>
      </div>

      <h4>Artifact Size</h4>
      <table id="artifact-table">
        <thead>
          <tr>
            <th>Artifact</th>
            <th>Size</th>
            <th>Size delta</th>
          </tr>
        </thead>
        <tbody id="artifact-body">
          <tr v-for="artifact in artifactData" :key="artifact.name">
            <td style="text-align: center">{{ artifact.name }}</td>
            <td>{{ artifact.size }}</td>
            <td>{{ artifact.sizeDelta }}</td>
          </tr>
        </tbody>
      </table>

      <hr style="margin: 20px 0" />
      <div class="tabs">
        <TabComponent
          tooltip="Statistics of executed rustc queries."
          title="Queries"
          :selected="activeTab === Tab.Queries"
          @click="activeTab = Tab.Queries"
        ></TabComponent>
        <TabComponent
          tooltip="Statistics of codegen units and mono item placement."
          title="Codegen units"
          :selected="activeTab === Tab.CodegenUnits"
          @click="activeTab = Tab.CodegenUnits"
        ></TabComponent>
      </div>
      <template v-if="activeTab === Tab.Queries">
        <QueryTable
          v-if="data !== null && selector !== null"
          :data="data"
          :scenario="selector.scenario"
        ></QueryTable>
      </template>
      <template v-if="activeTab === Tab.CodegenUnits">
        <CodegenTable
          v-if="data !== null && selector !== null"
          :data="data"
        ></CodegenTable>
      </template>
    </div>
  </div>
</template>

<style lang="scss" scoped>
table {
  border-collapse: collapse;
}

.tabs {
  display: flex;
  flex-direction: column;
  align-items: center;

  @media (min-width: 600px) {
    justify-content: center;
    flex-direction: row;
    align-items: normal;
  }
}

thead th {
  padding-left: 1em;
}

code {
  background-color: var(--color-surface-muted);
  border-radius: var(--radius-xs);
  user-select: all;
}

#artifact-table th {
  text-align: center;
}

#artifact-table td {
  padding: 0 0 0 20px;
}
</style>
