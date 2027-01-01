-- Langfuse 2.95.11 の表のうち、テナントの撤去が触るもの（`pg_dump -s` から、撤去に関わる列だけを残した）。
CREATE TYPE "AnnotationQueueObjectType" AS ENUM ('TRACE', 'OBSERVATION');
CREATE TYPE "CommentObjectType" AS ENUM ('TRACE', 'OBSERVATION', 'SESSION', 'PROMPT');
CREATE TABLE api_keys (id text PRIMARY KEY, public_key text NOT NULL UNIQUE, project_id text NOT NULL);
CREATE TABLE traces (id text PRIMARY KEY, project_id text NOT NULL, metadata jsonb, input jsonb, output jsonb);
CREATE TABLE observations (
    id text PRIMARY KEY, project_id text NOT NULL, trace_id text, metadata jsonb, input jsonb, output jsonb
);
CREATE TABLE scores (
    id text PRIMARY KEY, project_id text NOT NULL, trace_id text NOT NULL, observation_id text
);
CREATE TABLE comments (
    id text PRIMARY KEY, project_id text NOT NULL, object_type "CommentObjectType" NOT NULL,
    object_id text NOT NULL, content text NOT NULL
);
CREATE TABLE annotation_queue_items (
    id text PRIMARY KEY, project_id text NOT NULL, object_type "AnnotationQueueObjectType" NOT NULL,
    object_id text NOT NULL
);
CREATE TABLE job_executions (
    id text PRIMARY KEY, project_id text NOT NULL, job_input_trace_id text, job_input_observation_id text,
    job_output_score_id text REFERENCES scores (id) ON UPDATE CASCADE ON DELETE SET NULL
);
CREATE TABLE dataset_items (
    id text, project_id text, source_trace_id text, source_observation_id text, PRIMARY KEY (id, project_id)
);
CREATE TABLE dataset_run_items (
    id text, project_id text, dataset_item_id text NOT NULL, trace_id text NOT NULL, observation_id text,
    PRIMARY KEY (id, project_id),
    FOREIGN KEY (dataset_item_id, project_id) REFERENCES dataset_items (id, project_id)
        ON UPDATE CASCADE ON DELETE CASCADE
);
CREATE TABLE trace_media (id text PRIMARY KEY, project_id text NOT NULL, trace_id text NOT NULL);
CREATE TABLE observation_media (
    id text PRIMARY KEY, project_id text NOT NULL, trace_id text NOT NULL, observation_id text NOT NULL
);
