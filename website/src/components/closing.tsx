import { ButtonLink } from "./button-link";

export function Closing() {
  return (
    <section className="shell flex flex-col items-center py-28 text-center md:py-40">
      <img
        src="/logo.svg"
        alt=""
        width={96}
        height={96}
        loading="lazy"
        className="reveal size-20 md:size-24"
      />
      <h2 className="mt-8 text-title">把邮箱都放到一起</h2>
      <p className="mt-4 max-w-md text-lg text-muted">
        电脑和手机都能用，换一台设备也是熟悉的界面。
      </p>
      <div className="mt-8">
        <ButtonLink to="/download">获取 FluxMail</ButtonLink>
      </div>
    </section>
  );
}
