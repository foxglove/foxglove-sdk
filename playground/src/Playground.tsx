import { PlayFilledAlt, DocumentDownload } from "@carbon/icons-react";
import { DataSource, Layout, SelectLayoutParams } from "@foxglove/embed";
import { FoxgloveViewer, FoxgloveViewerInterface } from "@foxglove/embed-react";
import { Button, GlobalStyles, IconButton, Tooltip, Typography } from "@mui/material";
import { Allotment } from "allotment";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import toast, { Toaster } from "react-hot-toast";
import { tss } from "tss-react/mui";

import { Editor, EditorInterface } from "./Editor";
import { Runner } from "./Runner";
import { fontMonospace } from "./ThemeProvider";
import { getUrlState, setUrlState, UrlState } from "./urlState";

import "./Playground.css";
import "allotment/dist/style.css";

const useStyles = tss.create(({ theme }) => ({
  leftPane: {
    display: "flex",
    flexDirection: "column",
  },
  topBar: {
    flex: "0 0 auto",
    display: "flex",
    // Match the height of the app bar in the Foxglove app
    height: "44px",
    padding: "0 8px 0 16px",
    flexDirection: "row",
    alignItems: "center",
    justifyContent: "space-between",
    borderBottom: `1px solid ${theme.palette.divider}`,
    backgroundColor: theme.palette.background.paper,
    color: theme.palette.text.primary,
    container: "topBar / inline-size",
  },
  title: {
    "@container topBar (width < 480px)": {
      display: "none",
    },
  },
  controls: {
    display: "flex",
    flexGrow: 1,
    justifyContent: "flex-end",
    gap: 8,
  },
  toast: {
    fontSize: theme.typography.body1.fontSize,
    backgroundColor: theme.palette.background.paper,
    color: theme.palette.text.primary,
    boxShadow: theme.shadows[4],
  },
  toastMonospace: {
    maxWidth: "none",
    fontFamily: fontMonospace,
    overflow: "hidden",
    div: {
      whiteSpace: "pre-wrap",
    },
  },
}));

function setAndCopyUrlState(state: UrlState) {
  setUrlState(state);
  navigator.clipboard.writeText(window.location.href).then(
    () => toast.success("URL copied to clipboard"),
    () => toast.error("Failed to copy URL"),
  );
}

export function Playground(): React.JSX.Element {
  const runnerRef = useRef<Runner>(undefined);
  const editorRef = useRef<EditorInterface>(null);
  const viewerRef = useRef<FoxgloveViewerInterface>(null);
  const { cx, classes } = useStyles();
  const onViewerError = useCallback((msg: string) => {
    toast.error(msg);
  }, []);

  const [initialState] = useState(() => {
    try {
      return getUrlState();
    } catch (err) {
      toast.error(`Unable to restore from URL: ${String(err)}`);
      return undefined;
    }
  });
  const [selectedLayout, setSelectedLayout] = useState<SelectLayoutParams>(
    initialState?.layout != undefined
      ? {
          storageKey: LAYOUT_STORAGE_KEY,
          opaqueLayout: initialState.layout,
          force: true,
        }
      : {
          storageKey: LAYOUT_STORAGE_KEY,
          opaqueLayout: DEFAULT_LAYOUT_DATA,
          force: false,
        },
  );
  const viewerLayout = useMemo(() => withoutUserScripts(selectedLayout), [selectedLayout]);
  const [ready, setReady] = useState(false);
  const [mcapFilenames, setMcapFilenames] = useState<string[]>([]);
  const [dataSource, setDataSource] = useState<DataSource | undefined>();
  const layoutInputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    setReady(false);
    const runner = new Runner();
    runner.on("ready", () => {
      setReady(true);
    });
    runner.on("run-completed", (value) => {
      setMcapFilenames(value);
    });
    runner.on("set-layout", (layoutJson) => {
      try {
        setSelectedLayout({
          storageKey: LAYOUT_STORAGE_KEY,
          layout: JSON.parse(layoutJson) as Layout,
          force: true,
        });
      } catch (error) {
        toast.error(`Error setting layout: ${String(error)}`);
      }
    });
    runnerRef.current = runner;
    return () => {
      runner.dispose();
      runnerRef.current = undefined;
    };
  }, []);

  const run = useCallback(async () => {
    const runner = runnerRef.current;
    if (!runner) {
      return;
    }
    try {
      const code = editorRef.current?.getValue() ?? "";
      const layout = await viewerRef.current?.getLayout();
      setUrlState({ code, layout });
      // setUrlState() above is synchronous, so location.href includes this exact code/layout
      // state immediately.
      await runner.run(code, window.location.href);

      try {
        const files = await runner.readFiles();
        setDataSource({
          type: "file",
          file: files.map(({ name, data }) => new File([data], name)),
          compare: files.length > 1,
        });
      } catch (err) {
        toast.error(`Run failed: ${String(err)}`);
      }
    } catch (err) {
      toast.error(String(err), { className: cx(classes.toast, classes.toastMonospace) });
    }
  }, [classes, cx]);

  const share = useCallback(() => {
    const editor = editorRef.current;
    if (!editor) {
      return;
    }
    const viewer = viewerRef.current;
    if (!viewer) {
      return;
    }
    viewer
      .getLayout()
      .then((layout) => {
        setAndCopyUrlState({
          code: editor.getValue(),
          layout,
        });
      })
      .catch((err: unknown) => {
        toast.error(`Sharing failed: ${String(err)}`);
      });
  }, []);

  const chooseLayout = useCallback(() => {
    layoutInputRef.current?.click();
  }, []);

  const onLayoutSelected = useCallback((e: React.ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    if (!file) {
      return;
    }
    file
      .text()
      .then(JSON.parse)
      .then(
        (layout) => {
          setSelectedLayout({
            storageKey: LAYOUT_STORAGE_KEY,
            opaqueLayout: layout,
            force: true,
          });
          setAndCopyUrlState({ code: editorRef.current?.getValue() ?? "", layout });
        },
        (err: unknown) => {
          toast.error(`Failed to load layout: ${String(err)}`);
        },
      );
  }, []);

  const download = useCallback(async () => {
    const runner = runnerRef.current;
    if (!runner) {
      return;
    }
    try {
      const files = await runner.readFiles();

      for (const { name, data } of files) {
        const link = document.createElement("a");
        link.style.display = "none";
        document.body.appendChild(link);

        const url = URL.createObjectURL(new Blob([data], { type: "application/octet-stream" }));
        link.setAttribute("download", name);
        link.setAttribute("href", url);
        link.click();
        requestAnimationFrame(() => {
          link.remove();
          URL.revokeObjectURL(url);
        });
      }
    } catch (err) {
      toast.error(`Download failed: ${String(err)}`);
    }
  }, []);

  const [isRunning, setIsRunning] = useState(false);
  const onClickRun = useCallback(() => {
    setIsRunning(true);
    void run().finally(() => {
      setIsRunning(false);
    });
  }, [run]);

  return (
    <Allotment>
      <Allotment.Pane minSize={400} className={classes.leftPane}>
        <Toaster position="top-right" toastOptions={{ className: classes.toast }} />
        <GlobalStyles
          styles={(theme) => ({
            ":root": {
              // https://allotment.mulberryhousesoftware.com/docs/styling
              "--separator-border": theme.palette.divider,
              "--focus-border": theme.palette.divider,
              "--sash-hover-transition-duration": "0s",
            },
          })}
        />
        <div className={classes.topBar}>
          <Typography className={classes.title} variant="body1">
            Foxglove SDK Playground
          </Typography>
          <div className={classes.controls}>
            {mcapFilenames.length > 0 && (
              <Tooltip title={`Download ${new Intl.ListFormat("en-US").format(mcapFilenames)}`}>
                <IconButton onClick={() => void download()}>
                  <DocumentDownload />
                </IconButton>
              </Tooltip>
            )}
            <Button onClick={chooseLayout}>Upload layout</Button>
            <input
              ref={layoutInputRef}
              type="file"
              accept=".json"
              style={{ display: "none" }}
              onChange={onLayoutSelected}
            />
            <Button
              variant="contained"
              loading={!ready || isRunning}
              loadingPosition="start"
              onClick={onClickRun}
              startIcon={<PlayFilledAlt />}
            >
              Run
            </Button>
            <Button variant="outlined" onClick={share}>
              Share
            </Button>
          </div>
        </div>
        <Editor
          ref={editorRef}
          initialValue={initialState?.code ?? DEFAULT_CODE}
          onSave={share}
          runner={runnerRef}
        />
      </Allotment.Pane>
      <Allotment.Pane minSize={200}>
        <FoxgloveViewer
          ref={viewerRef}
          style={{ width: "100%", height: "100%", overflow: "hidden" }}
          data={dataSource}
          layout={viewerLayout}
          onError={onViewerError}
        />
      </Allotment.Pane>
    </Allotment>
  );
}

/**
 * Returns `params` with any user scripts removed from its layout. Playground layouts come from
 * shared URLs, uploaded files and the code being run, so the playground does not load user scripts
 * from any of them.
 */
function withoutUserScripts(params: SelectLayoutParams): SelectLayoutParams {
  if ("layout" in params && params.layout != undefined) {
    const { userScripts: _userScripts, ...layout } = params.layout;
    return { ...params, layout };
  }
  if ("opaqueLayout" in params && isObject(params.opaqueLayout)) {
    const {
      userNodes: _userNodes,
      userScripts: _userScripts,
      ...opaqueLayout
    } = params.opaqueLayout;
    return { ...params, opaqueLayout };
  }
  return params;
}

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value != undefined && !Array.isArray(value);
}

const DEFAULT_CODE = `\
import foxglove
import playground
from foxglove import Channel
from foxglove.channels import SceneUpdateChannel
from foxglove.messages import (
  Color,
  CubePrimitive,
  SceneEntity,
  SceneUpdate,
  Vector3,
)

scene_channel = SceneUpdateChannel("/scene")

with foxglove.open_mcap("playground.mcap") as writer:
  writer.write_metadata("foxglove.playground", {"url": playground.current_url})
  for i in range(10):
    size = 1 + 0.2 * i
    scene_channel.log(
      SceneUpdate(
        entities=[
          SceneEntity(
            cubes=[
              CubePrimitive(
                size=Vector3(x=size, y=size, z=size),
                color=Color(r=1.0, g=0, b=0, a=1.0),
              )
            ],
          ),
        ]
      ),
      log_time=i * 200_000_000,
    )
`;

// The viewer keeps the layout stored under this key across visits. Layouts stored under earlier
// keys may hold user scripts, so the key is versioned to leave them unused.
const LAYOUT_STORAGE_KEY = "playground-layout-v2";
const DEFAULT_LAYOUT_DATA = {
  configById: {
    "3D!1ehnpb2": {
      cameraState: {
        distance: 20,
        perspective: true,
        phi: 60,
        target: [0, 0, 0],
        targetOffset: [0, 0, 0],
        targetOrientation: [0, 0, 0, 1],
        thetaOffset: 45,
        fovy: 45,
        near: 0.5,
        far: 5000,
      },
      followMode: "follow-pose",
      scene: {},
      transforms: {},
      topics: {
        "/scene": {
          visible: true,
        },
      },
      layers: {
        grid: {
          visible: true,
          drawBehind: false,
          frameLocked: true,
          label: "Grid",
          instanceId: "7cfdaa56-0cc3-4576-b763-5a8882575cd4",
          layerId: "foxglove.Grid",
          size: 10,
          divisions: 10,
          lineWidth: 1,
          color: "#248eff",
          position: [0, 0, 0],
          rotation: [0, 0, 0],
        },
      },
      publish: {
        type: "point",
        poseTopic: "/move_base_simple/goal",
        pointTopic: "/clicked_point",
        poseEstimateTopic: "/initialpose",
        poseEstimateXDeviation: 0.5,
        poseEstimateYDeviation: 0.5,
        poseEstimateThetaDeviation: 0.26179939,
      },
      imageMode: {},
    },
    "RawMessages!2zn7j4u": {
      diffEnabled: false,
      diffMethod: "custom",
      diffTopicPath: "",
      showFullMessageForDiff: false,
      topicPath: "/scene",
      fontSize: 12,
    },
    "Plot!30ea437": {
      paths: [
        {
          value: "/scene.entities[:].cubes[0].size.x",
          enabled: true,
          timestampMethod: "receiveTime",
          label: "Cube size",
        },
      ],
      showXAxisLabels: true,
      showYAxisLabels: true,
      showLegend: true,
      legendDisplay: "floating",
      showPlotValuesInLegend: false,
      isSynced: true,
      xAxisVal: "timestamp",
      sidebarDimension: 240,
    },
  },
  globalVariables: {},
  userNodes: {},
  playbackConfig: {
    speed: 1,
  },
  drawerConfig: {
    tracks: [],
  },
  layout: {
    first: "3D!1ehnpb2",
    second: {
      direction: "row",
      second: "Plot!30ea437",
      first: "RawMessages!2zn7j4u",
      splitPercentage: 33,
    },
    direction: "column",
    splitPercentage: 60.57971014492753,
  },
};
