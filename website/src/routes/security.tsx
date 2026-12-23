import { createFileRoute } from "@tanstack/react-router";
import { Closing } from "~/components/closing";
import { PageTitle } from "~/components/page-title";
import { securityPoints } from "~/content/features";
import { pageHead } from "~/lib/head";

export const Route = createFileRoute("/security")({
  head: () =>
    pageHead({
      title: "隐私与安全：密码、跟踪像素和加密 | FluxMail",
      description:
        "FluxMail 把密码存进系统钥匙串，默认拦截邮件里的脚本、跟踪像素和远程图片，支持 OpenPGP 与 S/MIME 端到端加密，并检查发件人身份。",
      path: "/security",
      trail: [{ name: "隐私与安全", path: "/security" }],
    }),
  component: Security,
});

const details = [
  ...securityPoints,
  {
    title: "帮你看清是谁发来的",
    text: "FluxMail 会检查 DKIM、SPF 和 DMARC 这些发件人验证结果，让冒充别人的邮件更容易被发现。一键退订也只对通过签名验证的邮件开放。",
  },
  {
    title: "备份里没有密码",
    text: "备份包含设置、规则和联系人，不包含密码和登录凭据。加密用的私钥只在你选择时加入，并用口令保护。",
  },
];

const places = [
  { what: "密码、授权码、登录凭据", where: "系统钥匙串", leaves: "只在登录时发给你的邮箱服务商" },
  { what: "邮件和附件", where: "你的设备，以及你的邮箱服务商", leaves: "只在你发信或同步时传输" },
  { what: "垃圾邮件学习记录", where: "你的设备", leaves: "不会离开设备" },
  { what: "需要翻译的邮件正文", where: "不额外保存", leaves: "翻译时会发送给 Google 翻译" },
];

function Security() {
  return (
    <>
      <PageTitle
        title="你的信，只给你看"
        lead="FluxMail 直接连接你的邮箱服务商。下面写清楚了什么数据放在哪里，什么时候会离开你的设备。"
      />
      <section aria-labelledby="places" className="shell pb-20 md:pb-28">
        <h2 id="places" className="text-title">
          数据放在哪里
        </h2>
        <div className="mt-8 overflow-x-auto rounded-2xl border border-line bg-card">
          <table className="w-full min-w-160 text-left">
            <thead className="bg-sunken text-sm text-muted">
              <tr>
                <th scope="col" className="px-6 py-3 font-medium">
                  数据
                </th>
                <th scope="col" className="px-6 py-3 font-medium">
                  保存在
                </th>
                <th scope="col" className="px-6 py-3 font-medium">
                  什么时候离开设备
                </th>
              </tr>
            </thead>
            <tbody className="divide-y divide-line">
              {places.map(({ what, where, leaves }) => (
                <tr key={what}>
                  <th scope="row" className="px-6 py-5 font-medium">
                    {what}
                  </th>
                  <td className="px-6 py-5 text-muted">{where}</td>
                  <td className="px-6 py-5 text-muted">{leaves}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </section>
      <section aria-label="保护措施" className="border-t border-line">
        <div className="shell divide-y divide-line">
          {details.map(({ title, text }) => (
            <div key={title} className="grid gap-4 py-12 md:py-16 lg:grid-cols-2 lg:gap-16">
              <h2 className="text-2xl leading-snug md:text-3xl">{title}</h2>
              <p className="max-w-xl text-lg text-muted">{text}</p>
            </div>
          ))}
        </div>
      </section>
      <Closing />
    </>
  );
}
