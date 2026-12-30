// Runs esa-cli with the credentials of the current aliyun CLI profile, which esa-cli cannot read.
// Credentials already in the environment win. Without a usable profile, esa-cli uses its own login.
import { homedir } from "node:os";

interface AliyunConfig {
  current: string;
  profiles: {
    name: string;
    mode: string;
    access_key_id?: string;
    access_key_secret?: string;
    sts_token?: string;
  }[];
}

async function aliyunCredentials(): Promise<Record<string, string>> {
  const file = Bun.file(`${homedir()}/.aliyun/config.json`);
  if (!(await file.exists())) return {};
  const { current, profiles }: AliyunConfig = await file.json();
  const profile = profiles.find(({ name }) => name === current);
  // The other modes hold no key that can be used as it is.
  if (profile?.mode !== "AK" && profile?.mode !== "StsToken") return {};
  if (!profile.access_key_id || !profile.access_key_secret) return {};
  return {
    ALIBABA_CLOUD_ACCESS_KEY_ID: profile.access_key_id,
    ALIBABA_CLOUD_ACCESS_KEY_SECRET: profile.access_key_secret,
    ...(profile.mode === "StsToken" && profile.sts_token
      ? { ALIBABA_CLOUD_SECURITY_TOKEN: profile.sts_token }
      : {}),
  };
}

const inEnvironment = ["ESA", "ALIBABA_CLOUD"].some((prefix) =>
  ["ACCESS_KEY_ID", "ACCESS_KEY_SECRET", "SECURITY_TOKEN"].some(
    (name) => process.env[`${prefix}_${name}`],
  ),
);

const esa = Bun.spawn(["esa-cli", ...process.argv.slice(2)], {
  env: { ...process.env, ...(inEnvironment ? {} : await aliyunCredentials()) },
  stdio: ["inherit", "inherit", "inherit"],
});
process.exit(await esa.exited);
