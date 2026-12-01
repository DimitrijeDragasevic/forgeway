FROM node:22-alpine
WORKDIR /srv/app
COPY app/package*.json ./
RUN npm ci --omit=dev
COPY app/ ./
ENV HOST=0.0.0.0
EXPOSE 3000
CMD ["node", "server.js"]
