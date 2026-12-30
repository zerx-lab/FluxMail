import { createLink } from "@tanstack/react-router";
import type { ComponentProps } from "react";

const looks = {
  solid: "bg-accent text-on-accent hover:bg-accent-strong",
  quiet: "border border-line bg-card text-ink hover:bg-sunken",
  invert: "bg-paper text-ink hover:bg-card",
  invertQuiet: "border border-on-accent/25 text-on-accent hover:bg-on-accent/10",
};

export const buttonClass = (look: keyof typeof looks = "solid") =>
  `press inline-flex min-h-12 items-center justify-center rounded-xl px-6 font-medium ${looks[look]}`;

function Anchor({ look, ...props }: ComponentProps<"a"> & { look?: keyof typeof looks }) {
  // oxlint-disable-next-line jsx-a11y/anchor-has-content -- children arrive with the props
  return <a {...props} className={buttonClass(look)} />;
}

/** A link to another page that looks like a button. */
export const ButtonLink = createLink(Anchor);
