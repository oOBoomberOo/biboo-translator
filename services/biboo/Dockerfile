# oven/bun:1.2.2 index digest, checked 2026-12-14:
# sha256:e9382fda475d1ff0a939e925db3ca5a91b3b26cd71f23410dc5363262384bbc2
FROM oven/bun:1.2.2@sha256:e9382fda475d1ff0a939e925db3ca5a91b3b26cd71f23410dc5363262384bbc2

WORKDIR /app

COPY package.json /app
COPY bun.lock /app
RUN bun install --production --frozen-lockfile

COPY src/ /app/src

ENV STATUS_PORT=8090
EXPOSE 8090

# The image has no curl/wget; bun's fetch does the check.
HEALTHCHECK --interval=30s --timeout=5s --start-period=30s --retries=3 \
  CMD ["bun", "-e", "const r = await fetch(`http://127.0.0.1:${process.env.STATUS_PORT ?? 8090}/health`); process.exit(r.ok ? 0 : 1)"]

CMD ["bun", "/app/src/index.ts"]
