/**
 * 把一个已发布的 GitHub Release 镜像到 CNB（cnb.cool/zerx-lab/FluxMail），
 * 供应用内自更新与大陆访客下载。
 *
 * 用法：CNB_TOKEN=… bun .github/scripts/cnb_mirror.ts [tag]（须已登录 gh 或设 GH_TOKEN；省略 tag = 最新正式版）
 * - GitHub 是唯一事实源：按资产的大小与 sha256 逐个比对，只传缺失或不同的文件，可安全重跑、可补传。
 * - 源码不镜像到 CNB；Release 挂在 CNB 仓库默认分支 main 上（创建 Release 时自动打 tag）。
 * - 全部资产核对一致后才清理旧版本：CNB 免费对象存储为整个组织 100 GiB。
 */
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";

const API = "https://api.cnb.cool";
const CNB_REPO = "zerx-lab/FluxMail";
const GH_REPO = process.env.GH_REPO || "zerx-lab/FluxMail";
/** 保留的版本数：每版约 0.9 GiB。 */
const KEEP = { stable: 8, preview: 3 };
const CONCURRENCY = 4;
const ATTEMPTS = 3;
const TRANSFER_TIMEOUT_MS = 15 * 60_000;

interface GitHubAsset { name: string; size: number; digest: string | null }
interface GitHubRelease { tag_name: string; draft: boolean; prerelease: boolean; body: string | null; assets: GitHubAsset[] }
interface CnbAsset { name: string; size: number; hash_value?: string }
interface CnbRelease { id: string; tag_name: string; is_latest?: boolean; assets?: CnbAsset[] }

const TAG = /^v(\d+)\.(\d+)\.(\d+)(?:-rc\.(\d+))?$/;

/** 超出各渠道保留数量的旧 tag；`current` 永不清理，认不出的 tag 不碰。 */
export function prunableTags(tags: string[], current: string, keep = KEEP): string[] {
  const parsed = tags.flatMap((tag) => {
    const match = TAG.exec(tag);
    return match ? [{ tag, preview: match[4] !== undefined, version: match.slice(1).map((n) => Number(n ?? 0)) }] : [];
  });
  parsed.sort((a, b) => {
    for (let i = 0; i < a.version.length; i++) {
      if (a.version[i] !== b.version[i]) return b.version[i] - a.version[i];
    }
    return 0;
  });
  return [
    ...parsed.filter((r) => !r.preview).slice(keep.stable),
    ...parsed.filter((r) => r.preview).slice(keep.preview),
  ].map((r) => r.tag).filter((tag) => tag !== current);
}

/** CNB 上的附件是否与 GitHub 资产一致。 */
export function sameAsset(asset: GitHubAsset, mirrored: CnbAsset | undefined): boolean {
  return mirrored !== undefined && mirrored.size === asset.size &&
    asset.digest === `sha256:${mirrored.hash_value}`;
}

async function cnb(method: string, path: string, body?: unknown): Promise<Response> {
  const url = new URL(path, API);
  // verify_url 由接口返回：令牌只发给 CNB API。
  if (url.origin !== API) throw new Error(`refusing to send the CNB token to ${url.origin}`);
  const response = await fetch(url, {
    method,
    headers: {
      Authorization: `Bearer ${process.env.CNB_TOKEN}`,
      Accept: "application/json",
      "Content-Type": "application/json",
    },
    body: body === undefined ? undefined : JSON.stringify(body),
    signal: AbortSignal.timeout(60_000),
  });
  return response;
}

async function expectOk(response: Response, what: string): Promise<Response> {
  if (!response.ok) throw new Error(`${what}: HTTP ${response.status} ${(await response.text()).slice(0, 300)}`);
  return response;
}

async function cnbRelease(tag: string): Promise<CnbRelease | null> {
  const response = await cnb("GET", `/${CNB_REPO}/-/releases/tags/${encodeURIComponent(tag)}`);
  if (response.status === 404) return null;
  return await (await expectOk(response, "get CNB release")).json() as CnbRelease;
}

async function latestTag(): Promise<string> {
  return (await Bun.$`gh api repos/${GH_REPO}/releases/latest --jq .tag_name`.text()).trim();
}

async function ensureRelease(release: GitHubRelease): Promise<CnbRelease> {
  const latest = (await latestTag()) === release.tag_name;
  const existing = await cnbRelease(release.tag_name);
  if (existing) {
    if (latest && existing.is_latest !== true) {
      await expectOk(await cnb("PATCH", `/${CNB_REPO}/-/releases/${existing.id}`, {
        name: release.tag_name,
        body: release.body ?? "",
        draft: false,
        prerelease: release.prerelease,
        make_latest: "true",
      }), "mark CNB release latest");
    }
    return existing;
  }
  await expectOk(await cnb("POST", `/${CNB_REPO}/-/releases`, {
    tag_name: release.tag_name,
    name: release.tag_name,
    body: release.body ?? "",
    draft: false,
    prerelease: release.prerelease,
    make_latest: String(latest),
    target_commitish: "main",
  }), "create CNB release");
  const created = await cnbRelease(release.tag_name);
  if (!created) throw new Error(`CNB release ${release.tag_name} missing after creation`);
  return created;
}

async function mirrorAsset(tag: string, releaseId: string, asset: GitHubAsset, dir: string): Promise<void> {
  const path = join(dir, asset.name);
  await Bun.$`gh release download ${tag} --repo ${GH_REPO} --pattern ${asset.name} --dir ${dir} --clobber`.quiet();
  const file = Bun.file(path);
  const hasher = new Bun.CryptoHasher("sha256");
  for await (const chunk of file.stream()) hasher.update(chunk);
  if (file.size !== asset.size || `sha256:${hasher.digest("hex")}` !== asset.digest) {
    throw new Error("downloaded file does not match the GitHub digest");
  }
  const upload = await (await expectOk(
    await cnb("POST", `/${CNB_REPO}/-/releases/${releaseId}/asset-upload-url`, {
      asset_name: asset.name, size: asset.size, overwrite: true, ttl: 0,
    }), "request upload URL",
  )).json() as { upload_url: string; verify_url: string };
  await expectOk(await fetch(upload.upload_url, {
    method: "PUT", body: file, signal: AbortSignal.timeout(TRANSFER_TIMEOUT_MS),
  }), "upload");
  const confirm = new URL(upload.verify_url, API);
  confirm.searchParams.set("ttl", "0");
  await expectOk(await cnb("POST", confirm.href), "confirm upload");
  await rm(path, { force: true });
}

async function prune(current: string): Promise<void> {
  const releases: CnbRelease[] = [];
  for (let page = 1; ; page++) {
    const batch = await (await expectOk(
      await cnb("GET", `/${CNB_REPO}/-/releases?page=${page}&page_size=100`), "list CNB releases",
    )).json() as CnbRelease[];
    releases.push(...batch);
    if (batch.length < 100) break;
  }
  const stale = new Set(prunableTags(releases.map((r) => r.tag_name), current));
  for (const release of releases.filter((r) => stale.has(r.tag_name))) {
    await expectOk(await cnb("DELETE", `/${CNB_REPO}/-/releases/${release.id}`), `delete ${release.tag_name}`);
    console.log(`pruned ${release.tag_name}`);
  }
}

async function main(requested: string): Promise<void> {
  if (!process.env.CNB_TOKEN) throw new Error("CNB_TOKEN is not set");
  const tag = requested || await latestTag();
  if (!TAG.test(tag)) throw new Error(`invalid release tag '${tag}'`);
  // 草稿在此接口是 404：未转正的版本不会被镜像。
  const release = await Bun.$`gh api repos/${GH_REPO}/releases/tags/${tag}`.json() as GitHubRelease;
  if (release.draft) throw new Error(`${tag} is still a draft`);

  const mirrored = await ensureRelease(release);
  const present = new Map((mirrored.assets ?? []).map((a) => [a.name, a]));
  const queue = release.assets.filter((a) => !sameAsset(a, present.get(a.name)));
  console.log(`${tag}: ${release.assets.length} assets, ${queue.length} to mirror`);

  const dir = await mkdtemp(join(tmpdir(), "cnb-mirror-"));
  try {
    await Promise.all(Array.from({ length: CONCURRENCY }, async () => {
      for (let asset = queue.shift(); asset; asset = queue.shift()) {
        for (let attempt = 1; ; attempt++) {
          const started = performance.now();
          try {
            await mirrorAsset(tag, mirrored.id, asset, dir);
            console.log(`ok ${asset.name} ${asset.size} ${((performance.now() - started) / 1000).toFixed(1)}s`);
            break;
          } catch (error) {
            console.log(`::warning::${asset.name} attempt ${attempt}: ${error instanceof Error ? error.message : error}`);
            // 用尽后不中断其余文件：下面的总核对会让本次运行失败。
            if (attempt === ATTEMPTS) break;
            await Bun.sleep(2000 * 2 ** (attempt - 1));
          }
        }
      }
    }));
  } finally {
    await rm(dir, { recursive: true, force: true });
  }

  const result = new Map(((await cnbRelease(tag))?.assets ?? []).map((a) => [a.name, a]));
  const bad = release.assets.filter((a) => !sameAsset(a, result.get(a.name)));
  if (bad.length) throw new Error(`CNB does not match GitHub for: ${bad.map((a) => a.name).join(", ")}`);
  console.log(`${tag}: all ${release.assets.length} assets match GitHub`);
  await prune(tag);
}

if (import.meta.main) {
  try {
    await main(process.argv[2] ?? "");
  } catch (error) {
    console.error(`::error::${error instanceof Error ? error.message : error}`);
    process.exit(1);
  }
}
