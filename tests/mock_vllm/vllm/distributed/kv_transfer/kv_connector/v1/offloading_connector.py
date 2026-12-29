from __future__ import annotations


class OffloadingConnector:
    __slots__ = ("args", "kwargs")

    def __init__(self, vllm_config, role, kv_cache_config, **kwargs):
        self.args = locals()
        self.kwargs = kwargs
    def _max_loadable_tokens(self, request, num_computed_tokens):
        return None
    def build_connector_meta(self, scheduler_output):
        return None
    def build_connector_worker_meta(self):
        return None
    def get_external_cache_hit_sources(self, request, num_external_tokens):
        return None
    def get_finished(self, finished_req_ids):
        return None
    def get_kv_connector_stats(self):
        return None
    def get_num_new_matched_tokens(self, request, num_computed_tokens):
        return None
    def get_transfer_results(self, finished_req_ids):
        return None
    def handle_preemptions(self, kv_connector_metadata):
        return None
    def has_pending_push_work(self):
        return None
    def on_new_request(self, request):
        return None
    def register_kv_caches(self, kv_caches):
        return None
    def request_finished(self, request, block_ids):
        return None
    def request_finished_all_groups(self, request, block_ids):
        return None
    def reset_cache(self):
        return None
    def save_kv_layer(self, layer_name, kv_layer, attn_metadata):
        return None
    def shutdown(self):
        return None
    def start_load_kv(self, forward_context):
        return None
    def take_events(self):
        return None
    def update_connector_output(self, connector_output):
        return None
    def update_state_after_alloc(self, request, blocks, num_external_tokens):
        return None
    def wait_for_layer_load(self, layer_name):
        return None
    def wait_for_save(self):
        return None
