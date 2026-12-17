import { createContext, useContext, type ReactNode, type RefObject, type TextareaHTMLAttributes } from "react";

/** A review box's props: a textarea's, its value as a string, and a ref to focus it by. */
export type ReviewTextProps = Omit<TextareaHTMLAttributes<HTMLTextAreaElement>, "value" | "onChange"> & {
  value: string;
  onValue: (v: string) => void;
  inputRef?: RefObject<HTMLTextAreaElement | null>;
};

/**
 * The box a page's review comments are written in, when it has a better one than a textarea: the
 * pull request's page gives its mention box (people only: a review thread's mention tells a person
 * and summons no bot), without the diff's other pages loading it.
 */
export const ReviewTextBox = createContext<((p: ReviewTextProps) => ReactNode) | null>(null);

/** A review comment's box: the page's ([`ReviewTextBox`]), else a plain textarea. */
export function ReviewTextarea({ value, onValue, inputRef, ...rest }: ReviewTextProps) {
  const box = useContext(ReviewTextBox);
  if (box) return box({ value, onValue, inputRef, ...rest });
  return <textarea ref={inputRef} value={value} onChange={(e) => onValue(e.target.value)} {...rest} />;
}
